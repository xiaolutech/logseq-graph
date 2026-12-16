use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::WriteError;
use crate::document::{extract_page_refs, PageDocument, PageFacts, RenameDocument};
use crate::domain::{page_name_key, GraphMetadata, PageKind, PageMetadata, PageVersion, Read};
use crate::engine::snapshot::{page_version, snapshot_from_text};
use crate::engine::{baseline_for, EngineError, Graph};
use crate::source::{
    content_fingerprint, GraphSource, PageFile, RenameIntent, RenameStep, ScanLock, SourceError,
    PAGES_DIR,
};

type Inventory = BTreeMap<PathBuf, (PageFile, String)>;

impl Graph {
    /// Rename an ordinary Markdown page at the exact folded name and version supplied.
    ///
    /// A refusal writes no page bytes. After the durable intent is recorded an interruption
    /// leaves a recoverable operation; opening the graph finishes a verified prefix forward.
    /// The index publishes all affected pages together, but files are installed individually.
    pub fn rename_page(
        &mut self,
        old_name: &str,
        new_name: &str,
        base_version: &PageVersion,
    ) -> Result<Read<PageMetadata>, WriteError> {
        self.rename_page_impl(old_name, new_name, Some(base_version))
    }

    /// Rename the current version under the write lock, for Logseq's unversioned API.
    pub fn rename_page_current(
        &mut self,
        old_name: &str,
        new_name: &str,
    ) -> Result<Read<PageMetadata>, WriteError> {
        self.rename_page_impl(old_name, new_name, None)
    }

    fn rename_page_impl(
        &mut self,
        old_name: &str,
        new_name: &str,
        base_version: Option<&PageVersion>,
    ) -> Result<Read<PageMetadata>, WriteError> {
        let lock = self.begin_write()?;
        if self.journal.is_present()? {
            return Err(refused(
                "a cross-page move is pending; reopen the graph first",
            ));
        }
        let current = GraphSource::open(self.source.root())?;
        if current.signature() != self.source.signature() {
            return Err(refused(
                "graph configuration changed; refresh the graph first",
            ));
        }
        let intent = self.plan_rename(&current, old_name, new_name, base_version)?;
        if self.rename_prefix(&current, &intent)?.0 != 0 {
            return Err(refused("rename inputs changed during preflight"));
        }
        intent.write(&lock).map_err(|error| match error {
            SourceError::Committed { .. } => pending(error),
            _ => error.into(),
        })?;
        let metadata = self.finish_rename(&current, &intent).map_err(pending)?;
        let page = self
            .index
            .page_metadata(new_name)
            .map_err(pending)?
            .ok_or_else(|| pending("committed destination is missing from the index"))?;
        RenameIntent::clear(&lock).map_err(pending)?;
        Ok(Read::new(page, self.read_meta(metadata, self.is_stale())))
    }

    fn plan_rename(
        &self,
        source: &GraphSource,
        old_name: &str,
        new_name: &str,
        version: Option<&PageVersion>,
    ) -> Result<RenameIntent, WriteError> {
        let old = page_name_key(old_name);
        let new = page_name_key(new_name);
        if old == new {
            return Err(refused("identical or case-only page names"));
        }
        if [old_name, new_name]
            .iter()
            .any(|name| name.contains('/') || name.contains("[["))
        {
            return Err(refused("namespace and nested titles cannot be renamed"));
        }
        if new_name.trim() != new_name
            || new_name.contains(['[', ']', '|', '#', '\\', '{', '}', '`'])
        {
            return Err(refused("destination is not an unambiguous wiki target"));
        }
        let stem = source.name_format().encode(new_name).map_err(|error| {
            WriteError::PageNameNotEncodable {
                name: new_name.to_owned(),
                reason: error.reason().to_owned(),
            }
        })?;
        let destination = Path::new(PAGES_DIR).join(format!("{stem}.md"));
        let inventory = source.rename_inventory()?;
        let mut subject = None;
        let mut titles = BTreeSet::new();
        let mut inputs = Vec::with_capacity(inventory.len());
        for (path, (file, text)) in &inventory {
            let title = file.name_in(text);
            let key = page_name_key(&title);
            if key == old {
                subject = Some(path);
            }
            if !titles.insert(key.clone()) {
                return Err(refused("more than one file has the same governing title"));
            }
            inputs.push((path, text, title, key));
        }
        let old_path = subject.ok_or_else(|| WriteError::PageNotFound {
            page: old_name.to_owned(),
        })?;
        let (file, original) = &inventory[old_path];
        if file.kind() == PageKind::Journal {
            return Err(refused("journal pages cannot be renamed"));
        }
        if let Some(version) = version {
            if page_version(original) != *version {
                return Err(WriteError::StaleVersion {
                    page: old_name.to_owned(),
                    base_version: version.clone(),
                    current: Box::new(snapshot_from_text(&file.name_in(original), original)),
                });
            }
        }
        if source.rename_path_hash(&destination)?.is_some()
            || self.index.page_metadata(new_name)?.is_some()
            || self.index.file_baseline(&destination)?.is_some()
        {
            return Err(refused(format!("destination {new_name:?} already exists")));
        }
        if source.rename_configuration_references(&old) {
            return Err(refused("the page is configured as a favorite or home page"));
        }
        if self
            .index
            .page_file(old_name)?
            .is_some_and(|indexed| indexed != *old_path)
        {
            return Err(refused(
                "the indexed source path differs from the current source; refresh the graph first",
            ));
        }
        let old_namespace = format!("{old}/");
        let new_namespace = format!("{new}/");
        let mut files = BTreeMap::new();
        let mut steps = vec![RenameStep {
            path: destination,
            post: None,
        }];
        for (path, text, title, key) in inputs {
            if extract_page_refs(&title)
                .iter()
                .any(|target| page_name_key(target) == old)
            {
                return Err(refused("the source appears in a nested page title"));
            }
            let document = RenameDocument::new(text);
            let claims = document.claims();
            if key == new
                || key.starts_with(&new_namespace)
                || claims.contains(&new)
                || claims.iter().any(|claim| claim.starts_with(&new_namespace))
            {
                return Err(refused(format!(
                    "destination {new_name:?} already has a page or claim"
                )));
            }
            if key.starts_with(&old_namespace)
                || claims.iter().any(|claim| claim.starts_with(&old_namespace))
            {
                return Err(refused("the source has namespace descendants"));
            }
            if path != old_path && document.aliases().any(|alias| page_name_key(&alias) == old) {
                return Err(refused("the source name is also another page's alias"));
            }
            let hash = content_fingerprint(text);
            let candidate = document
                .rewrite(&old, new_name, path == old_path)
                .map_err(|reason| refused(format!("{}: {reason}", path.display())))?;
            if let Some(candidate) = candidate.or_else(|| (path == old_path).then(|| text.clone()))
            {
                if source.rename_path_hash(path)? != Some(hash) {
                    return Err(refused(format!(
                        "{} changed during preflight",
                        path.display()
                    )));
                }
                if path == old_path {
                    if PageFacts::title_in(&candidate).is_some_and(|title| title != new_name) {
                        return Err(refused("destination title does not round-trip"));
                    }
                    steps[0].post = Some(candidate);
                } else {
                    steps.push(RenameStep {
                        path: path.clone(),
                        post: Some(candidate),
                    });
                }
            }
            files.insert(path.clone(), hash);
        }
        steps.push(RenameStep {
            path: old_path.clone(),
            post: None,
        });
        Ok(RenameIntent {
            signature: source.rename_signature(),
            files,
            steps,
        })
    }

    pub(crate) fn recover_rename(&mut self, lock: &ScanLock) -> Result<(), EngineError> {
        let ScanLock::Held(lock) = lock else {
            return crate::source::require_no_pending_rename(&self.write_lock_dir)
                .map_err(EngineError::from);
        };
        let Some(intent) = RenameIntent::read(lock)? else {
            return Ok(());
        };
        if self.journal.is_present()? {
            return Err(unsafe_recovery("both a move and a rename are pending"));
        }
        let source = GraphSource::open(self.source.root())?;
        self.finish_rename(&source, &intent)?;
        RenameIntent::clear(lock)?;
        Ok(())
    }

    fn rename_prefix(
        &self,
        source: &GraphSource,
        intent: &RenameIntent,
    ) -> Result<(usize, Inventory), EngineError> {
        if GraphSource::open(source.root())?.rename_signature() != intent.signature {
            return Err(unsafe_recovery("the graph configuration changed"));
        }
        let inventory = source.rename_inventory()?;
        let mut observed: BTreeMap<_, _> = inventory
            .iter()
            .map(|(path, (_, text))| (path.clone(), content_fingerprint(text)))
            .collect();
        let mut unchanged = intent.files.clone();
        let mut prefix = 0;
        let mut before_step = false;
        for step in &intent.steps {
            let actual = observed.remove(&step.path);
            if source.rename_path_hash(&step.path)? != actual {
                return Err(unsafe_recovery(format!(
                    "{} changed while observing the graph",
                    step.path.display()
                )));
            }
            let pre = unchanged.remove(&step.path);
            let post = step.post.as_deref().map(content_fingerprint);
            if actual == pre {
                before_step = true;
            } else if actual == post && !before_step {
                prefix += 1;
            } else {
                return Err(unsafe_recovery(format!(
                    "{} has an unexpected fingerprint or operation order",
                    step.path.display()
                )));
            }
        }
        if observed != unchanged {
            return Err(unsafe_recovery(
                "another Markdown input was added, removed or changed",
            ));
        }
        Ok((prefix, inventory))
    }

    fn finish_rename(
        &mut self,
        source: &GraphSource,
        intent: &RenameIntent,
    ) -> Result<GraphMetadata, EngineError> {
        let fresh = !self.index.configuration_matches(source.signature())?;
        if fresh && !self.index.file_baseline_paths()?.is_empty() {
            return Err(unsafe_recovery(
                "the index has a different configuration generation",
            ));
        }
        let (prefix, _) = self.rename_prefix(source, intent)?;
        for step in &intent.steps[..prefix] {
            source.sync_rename_path(&step.path)?;
        }
        for step in &intent.steps[prefix..] {
            source.rename_install(step, intent.files.get(&step.path).copied())?;
        }
        self.project_rename(source, intent, fresh)
    }

    fn project_rename(
        &mut self,
        source: &GraphSource,
        intent: &RenameIntent,
        fresh: bool,
    ) -> Result<GraphMetadata, EngineError> {
        let (landed, mut inventory) = self.rename_prefix(source, intent)?;
        if landed != intent.steps.len() {
            return Err(unsafe_recovery("the on-disk rename did not fully land"));
        }
        let old_path = &intent
            .steps
            .last()
            .ok_or_else(|| unsafe_recovery("empty intent"))?
            .path;
        let mut pages = Vec::new();
        let mut changed = fresh || self.index.file_baseline(old_path)?.is_some();
        if !fresh {
            let touched: BTreeSet<_> = intent
                .steps
                .iter()
                .map(|step| step.path.as_path())
                .collect();
            inventory.retain(|path, _| touched.contains(path.as_path()));
        }
        for (path, (file, text)) in inventory {
            let baseline = baseline_for(file.metadata(), &text);
            changed |= self
                .index
                .file_baseline(&path)?
                .is_none_or(|previous| previous.content_hash() != baseline.content_hash());
            pages.push((
                path,
                file.fallback_name().to_owned(),
                file.journal_date(),
                PageDocument::parse(&text),
                baseline,
            ));
        }
        if changed {
            Ok(self.index.publish_rename(
                old_path,
                &pages,
                fresh.then_some(source.signature()),
                source.property_rules(),
                |title| source.journal_title_day(title),
            )?)
        } else {
            Ok(self.index.metadata()?)
        }
    }
}

fn refused(reason: impl Into<String>) -> WriteError {
    WriteError::RenameRefused {
        reason: reason.into(),
    }
}

fn pending(error: impl std::fmt::Display) -> WriteError {
    WriteError::RenamePending {
        reason: error.to_string(),
    }
}

fn unsafe_recovery(reason: impl std::fmt::Display) -> EngineError {
    EngineError::StaleIndex {
        reason: format!("cannot verify page rename: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::Fixture;
    use super::*;
    use crate::domain::{BlockId, BlockSelector};
    use crate::engine::{Freshness, OpenOptions};
    use std::fs;

    const OLD: &str = "pages/filename.md";
    const REFS: &str = "pages/refs.md";
    const DURABLE: &str = "01234567-89ab-cdef-0123-456789abcdef";
    const SUBJECT: &str = "TiTle::  Alpha  \r\nalias:: Stable alias\r\n\r\n- self [[alpha]]\r\n  id:: 01234567-89ab-cdef-0123-456789abcdef\r\n  - child\r\n";
    const FROM: &str = "summary:: [[alpha]]\n\n- [[ Alpha |alpha label]] [[ALPHA][description]] #[[Alpha]] #Alpha [[Stable alias]] ((01234567-89ab-cdef-0123-456789abcdef))\n- `[[Alpha]]`\n- ```md\n  [[Alpha]]\n  ```\n";
    const TO: &str = "summary:: [[New name]]\n\n- [[ New name |alpha label]] [[New name][description]] #[[New name]] #[[New name]] [[Stable alias]] ((01234567-89ab-cdef-0123-456789abcdef))\n- `[[Alpha]]`\n- ```md\n  [[Alpha]]\n  ```\n";

    fn setup(label: &str) -> Fixture {
        let fixture = Fixture::new(label);
        fixture.write(OLD, SUBJECT);
        fixture.write(REFS, FROM);
        fixture.write("pages/stable.md", "- unchanged\n");
        fs::create_dir(fixture.graph_root.join("journals")).expect("journals");
        fixture.write("journals/2026_08_13.md", "- [[alpha]]\n");
        fixture
    }

    fn selector(graph: &mut Graph, name: &str, block: usize) -> BlockSelector {
        graph
            .page_blocks(name)
            .expect("blocks")
            .into_value()
            .expect("page")[block]
            .selector()
            .clone()
    }

    #[test]
    fn rename_publishes_one_revision_preserving_durable_and_unaffected_selectors() {
        let fixture = setup("rename");
        let mut graph = fixture.open(None);
        let child = selector(&mut graph, "Alpha", 1);
        let reference = selector(&mut graph, "refs", 0);
        let stable = selector(&mut graph, "stable", 0);
        let before = graph.index.metadata().expect("metadata").revision();
        let renamed = graph
            .rename_page("ALPHA", "New name", &page_version(SUBJECT))
            .expect("rename");
        assert_eq!(renamed.meta().revision(), before + 1);
        assert_eq!(
            fixture.read("pages/New name.md"),
            SUBJECT
                .replace("Alpha  ", "New name  ")
                .replace("[[alpha]]", "[[New name]]")
        );
        assert!(!fixture.graph_root.join(OLD).exists());
        assert_eq!(fixture.read(REFS), TO);
        assert_eq!(fixture.read("journals/2026_08_13.md"), "- [[New name]]\n");
        assert_eq!(fixture.read("pages/stable.md"), "- unchanged\n");
        assert!(graph
            .index
            .file_baseline(Path::new(OLD))
            .expect("baseline")
            .is_none());
        assert!(graph
            .page_metadata("Alpha")
            .expect("old claim")
            .value()
            .is_none());
        assert!(graph
            .backlinks("Alpha")
            .expect("old backlinks")
            .value()
            .is_empty());
        assert!(!graph
            .backlinks("New name")
            .expect("new backlinks")
            .value()
            .is_empty());
        assert!(graph
            .page_metadata("Stable alias")
            .expect("alias")
            .value()
            .is_some());
        assert!(graph.block(&child).expect("old child").value().is_none());
        assert!(graph
            .block(&reference)
            .expect("old reference")
            .value()
            .is_none());
        assert!(graph
            .block(&stable)
            .expect("stable selector")
            .value()
            .is_some());
        assert!(graph
            .block(&BlockSelector::Durable(
                BlockId::parse(DURABLE).expect("uuid")
            ))
            .expect("durable")
            .value()
            .is_some());
    }

    #[test]
    fn rename_moves_unchanged_subject_bytes_and_reprojects_only_referrer_files() {
        let fixture = Fixture::new("rename-unchanged-subject");
        let subject = "\u{feff}- subject\r\n- no self reference";
        let stable = "\u{feff}- unrelated [[Elsewhere]]\r\n  `[[Alpha]]`";
        fixture.write("pages/Alpha.md", subject);
        fixture.write("pages/stable.md", stable);
        for file in 0..12 {
            fixture.write(&format!("pages/ref{file}.md"), "- [[Alpha]]\n");
        }
        let mut graph = fixture.open(None);
        let stable_selector = selector(&mut graph, "stable", 0);
        graph
            .rename_page("Alpha", "Destination", &page_version(subject))
            .expect("rename");

        assert_eq!(fixture.read("pages/Destination.md"), subject);
        assert_eq!(fixture.read("pages/stable.md"), stable);
        assert_eq!(selector(&mut graph, "stable", 0), stable_selector);
        for file in 0..12 {
            let name = format!("ref{file}");
            assert_eq!(
                fixture.read(&format!("pages/{name}.md")),
                "- [[Destination]]\n"
            );
            let blocks = graph
                .page_blocks(&name)
                .expect("blocks")
                .into_value()
                .expect("page");
            assert_eq!(blocks[0].text(), "[[Destination]]");
        }
    }

    #[test]
    fn rename_updates_callout_links_without_changing_task_syntax() {
        let fixture = setup("rename-callout");
        fixture.write(
            REFS,
            "- TODO [#A] start\n  #+BEGIN_NOTE\n  [[Alpha]]\n  #+END_NOTE\n",
        );
        let mut graph = fixture.open(None);
        graph
            .rename_page("Alpha", "Destination", &page_version(SUBJECT))
            .expect("rename referrer in a callout");
        assert_eq!(
            fixture.read(REFS),
            "- TODO [#A] start\n  #+BEGIN_NOTE\n  [[Destination]]\n  #+END_NOTE\n"
        );
        fixture.write("pages/unindexed.md", "- DOING new task\n");
        let error = graph
            .rename_page(
                "Destination",
                "Doing",
                &page_version(&fixture.read("pages/Destination.md")),
            )
            .expect_err("unindexed task marker claims Doing");
        assert!(
            error.to_string().contains("already has a page or claim"),
            "{error}"
        );
    }

    #[test]
    fn rename_refuses_collisions_and_unsafe_references_without_writes() {
        for (extra, new, message) in [
            ("- plain", "ALPHA", "case-only"),
            ("- plain", "refs", "already exists"),
            ("alias:: Target", "Target", "already exists"),
            ("- #[[Target]]", "Target", "already exists"),
            ("- [[Target/Child]]", "Target", "already exists"),
            ("- [[Alpha/Child]]", "Target", "namespace descendants"),
            ("alias:: Alpha", "Target", "another page's alias"),
            ("tags:: unrelated, Alpha", "Target", "plain alias or tag"),
            ("- {{embed [[Alpha]]}}", "Target", "macro"),
            ("- #+BEGIN_QUERY\n  {:query [:find ?b :where [?p :block/name \"alpha\"]]}\n  #+END_QUERY", "Target", "advanced query"),
        ] {
            let fixture = setup("rename-refusal");
            fixture.write(REFS, extra);
            let mut graph = fixture.open(None);
            let revision = graph.index.metadata().expect("metadata").revision();
            let error = graph.rename_page("Alpha", new, &page_version(SUBJECT)).expect_err("refused");
            assert!(error.to_string().contains(message), "{error}");
            assert_eq!(fixture.read(OLD), SUBJECT);
            assert_eq!(fixture.read(REFS), extra);
            assert_eq!(graph.index.metadata().expect("metadata").revision(), revision);
            assert!(crate::source::require_no_pending_rename(&graph.write_lock_dir).is_ok());
        }
    }

    #[test]
    fn rename_does_not_rewrite_an_embed_uuid_as_a_page_name() {
        let fixture = setup("rename-embed-uuid");
        let path = format!("pages/{DURABLE}.md");
        let source = "- page named like a block\n";
        let reference = format!("- {{{{embed (({DURABLE}))}}}}\n");
        fixture.write(&path, source);
        fixture.write(REFS, &reference);
        let mut graph = fixture.open(None);
        let revision = graph.index.metadata().expect("metadata").revision();
        let error = graph
            .rename_page(DURABLE, "Target", &page_version(source))
            .expect_err("cannot rewrite a block UUID");
        assert!(
            error.to_string().contains("affected query or macro"),
            "{error}"
        );
        assert_eq!(fixture.read(&path), source);
        assert_eq!(fixture.read(REFS), reference);
        assert_eq!(
            graph.index.metadata().expect("metadata").revision(),
            revision
        );
    }

    #[test]
    fn every_rename_prefix_recovers_on_original_and_fresh_indexes() {
        for fresh in [false, true] {
            for stop in 0..=5 {
                let fixture = setup("rename-recovery");
                let mut graph = fixture.open(None);
                let revision = graph.index.metadata().expect("metadata").revision();
                let lock = graph.begin_write().expect("lock");
                let intent = graph
                    .plan_rename(&graph.source, "Alpha", "New name", None)
                    .expect("plan");
                assert_eq!(intent.steps.len(), 4);
                intent.write(&lock).expect("intent");
                for step in intent.steps.iter().take(stop) {
                    graph
                        .source
                        .rename_install(step, intent.files.get(&step.path).copied())
                        .expect("install");
                }
                if stop == 5 {
                    let source = graph.source.clone();
                    graph
                        .project_rename(&source, &intent, false)
                        .expect("commit before cleanup");
                }
                drop(lock);
                drop(graph);
                let index = if fresh {
                    fixture.root.join("fresh/index.db")
                } else {
                    fixture.index_path.clone()
                };
                let mut reopened = Graph::open(
                    OpenOptions::new(&fixture.graph_root, index)
                        .with_startup_scan(false)
                        .with_freshness(Freshness::LastScan),
                )
                .expect("recover");
                assert_eq!(fixture.read(REFS), TO);
                assert!(!fixture.graph_root.join(OLD).exists());
                assert!(reopened
                    .page_metadata("New name")
                    .expect("promoted")
                    .value()
                    .is_some());
                assert_eq!(
                    reopened.index.metadata().expect("revision").revision(),
                    if fresh { 1 } else { revision + 1 }
                );
                assert!(crate::source::require_no_pending_rename(&reopened.write_lock_dir).is_ok());
            }
        }
    }

    #[test]
    fn foreign_bytes_and_impossible_order_keep_the_intent_and_block_writes_and_scans() {
        for foreign in [false, true] {
            let fixture = setup("rename-unsafe-recovery");
            let mut graph = fixture.open(None);
            let mut other = fixture.open(None);
            let lock = graph.begin_write().expect("lock");
            let intent = graph
                .plan_rename(&graph.source, "Alpha", "New name", None)
                .expect("plan");
            intent.write(&lock).expect("intent");
            if foreign {
                fixture.write(REFS, "- foreign edit\n");
            } else {
                let step = &intent.steps[2];
                graph
                    .source
                    .rename_install(step, intent.files.get(&step.path).copied())
                    .expect("wrong order");
            }
            drop(lock);
            assert!(other.append_block("refs", "not appended").is_err());
            assert!(other.rescan().is_err());
            drop(graph);
            drop(other);
            assert!(
                Graph::open(OpenOptions::new(&fixture.graph_root, &fixture.index_path)).is_err()
            );
            assert_eq!(fixture.read(OLD), SUBJECT);
            assert_eq!(
                fixture.read(REFS),
                if foreign { "- foreign edit\n" } else { TO }
            );
            assert!(!fixture.graph_root.join("pages/New name.md").exists());
        }
    }

    #[test]
    fn journal_subject_and_occupied_path_are_refused_before_recording_intent() {
        let fixture = setup("rename-path-refusal");
        let mut graph = fixture.open(None);
        fs::create_dir(fixture.graph_root.join("pages/Occupied.md")).expect("occupied destination");
        for (old, new, message) in [
            ("Aug 13th, 2026", "Target", "journal pages"),
            ("Alpha", "Occupied", "not a directory or symlink"),
        ] {
            let error = graph
                .rename_page_current(old, new)
                .expect_err("unwritten refusal");
            assert!(error.to_string().contains(message), "{error}");
            assert_eq!(fixture.read(OLD), SUBJECT);
            assert_eq!(fixture.read(REFS), FROM);
            assert!(crate::source::require_no_pending_rename(&graph.write_lock_dir).is_ok());
        }
    }

    #[test]
    fn a_failed_projection_keeps_landed_bytes_and_the_old_index_until_reopen() {
        let fixture = setup("rename-index-failure");
        let mut graph = fixture.open(None);
        let before = graph.index.metadata().expect("metadata").revision();
        graph
            .index
            .install_test_replacement_trigger()
            .expect("fault");
        let error = graph
            .rename_page_current("Alpha", "New name")
            .expect_err("publication fails");
        assert!(matches!(error, WriteError::RenamePending { .. }));
        assert_eq!(fixture.read(REFS), TO);
        assert!(!fixture.graph_root.join(OLD).exists());
        assert_eq!(graph.index.metadata().expect("metadata").revision(), before);
        assert!(graph
            .index
            .page_metadata("Alpha")
            .expect("old page")
            .is_some());
        graph
            .index
            .drop_test_replacement_trigger()
            .expect("clear fault");
        drop(graph);
        let reopened = Graph::open(
            OpenOptions::new(&fixture.graph_root, &fixture.index_path).with_startup_scan(false),
        )
        .expect("recover");
        assert_eq!(
            reopened.index.metadata().expect("metadata").revision(),
            before + 1
        );
        assert!(reopened
            .index
            .page_metadata("Alpha")
            .expect("old page")
            .is_none());
    }
}
