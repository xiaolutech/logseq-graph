//! Shadow preparation and catch-up run unlocked; publication requires a zero-delta verification.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::document::PageDocument;
use crate::domain::page_name_key;
use crate::index::{scan_path_order, FileBaseline, PreparedPage, ScanPage, Shadow};
use crate::source::{ChangeCheck, FileMetadata, GraphSource, PageFile, WriteLock};

use super::{baseline_for, EngineError, Graph, ScanMode};

const SHADOW_CATCHUP_ROUNDS: usize = 8;

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CatchupStage {
    Applying,
    Verifying,
}

#[cfg(test)]
pub(super) type CatchupHook =
    std::sync::mpsc::Sender<(usize, CatchupStage, std::sync::mpsc::Sender<()>)>;

struct ShadowDelta {
    changed: Vec<PageFile>,
    removed: Vec<std::path::PathBuf>,
}

#[derive(Debug)]
struct PreparedFile {
    file: PageFile,
    baseline: Option<FileBaseline>,
    projection: Option<PreparedPage>,
}

impl PreparedFile {
    fn take_page(&mut self) -> Option<ScanPage> {
        Some(ScanPage {
            path: self.file.relative_path().to_owned(),
            name: self.file.name().to_owned(),
            date: self.file.journal_date(),
            baseline: self.baseline?,
            projection: self.projection.take(),
        })
    }
}

#[derive(Debug)]
struct PreparedScan {
    source: Arc<GraphSource>,
    files: Vec<PreparedFile>,
    full: bool,
}

impl Graph {
    pub(super) fn duplicate_replacement(
        &self,
        title: &str,
    ) -> Result<Option<(PathBuf, ScanPage)>, EngineError> {
        let paths: HashSet<_> = self.index.unprojected_files()?.into_iter().collect();
        if paths.is_empty() {
            return Ok(None);
        }
        let mut files = self.source.discover_files()?;
        let actual: HashSet<_> = files.iter().map(PageFile::relative_path).collect();
        let renamed: HashMap<_, _> = paths
            .iter()
            .filter(|path| !actual.contains(path.as_path()))
            .map(|path| (path.to_string_lossy().to_lowercase(), path))
            .collect();
        files.sort_unstable_by(|a, b| scan_path_order(a.relative_path(), b.relative_path()));
        let target = page_name_key(title);
        for file in files {
            let path = file.relative_path();
            let previous = match paths.get(path) {
                Some(previous) => previous,
                None => {
                    let Some(&previous) = renamed.get(&path.to_string_lossy().to_lowercase())
                    else {
                        continue;
                    };
                    if self.index.page_name_for_path(path)?.is_some() {
                        continue;
                    }
                    previous
                }
            };
            let mut file =
                self.prepare_scan_file(&self.source, file, ScanMode::ReadEveryFile, true)?;
            if file
                .projection
                .as_ref()
                .is_some_and(|page| page_name_key(page.name(file.file.name())) == target)
            {
                return Ok(file.take_page().map(|page| (previous.clone(), page)));
            }
        }
        Ok(None)
    }

    pub(super) fn scan_prepared(
        &mut self,
        mode: ScanMode,
        started: std::time::SystemTime,
    ) -> Result<(), EngineError> {
        let mut force = false;
        let mut remaining = SHADOW_CATCHUP_ROUNDS;
        loop {
            let mut prepared = self.prepare_scan(mode, force)?;
            let shadow = if prepared.full {
                Some(self.build_shadow(&mut prepared)?)
            } else {
                None
            };
            #[cfg(test)]
            if let Some((prepared, resume)) = self.test_scan_prepare.take() {
                prepared.send(()).expect("scan test is waiting");
                resume.recv().expect("scan test resumes preparation");
            }
            if let Some(shadow) = shadow {
                if self.publish_shadow(prepared, shadow, &mut remaining, started)? {
                    return Ok(());
                }
                force = true;
                continue;
            }
            let lock =
                WriteLock::acquire_for_scan(&self.write_lock_dir, Some(self.write_lock_wait))?;
            let state = Arc::clone(&self.scan_state);
            let operation = state.lock_operation();
            self.refresh_index()?;
            let current = GraphSource::open(self.source.root())?;
            if current.signature() != prepared.source.signature() {
                drop(operation);
                drop(lock);
                continue;
            }
            let committed = self.commit_prepared(prepared, mode)?;
            if committed {
                state.scan_finished(started, None, Some(&self.source));
                return Ok(());
            }
            drop(operation);
            drop(lock);
            force = true;
        }
    }

    fn prepare_scan(&mut self, mode: ScanMode, force: bool) -> Result<PreparedScan, EngineError> {
        self.refresh_index()?;
        let source = Arc::new(GraphSource::open(self.source.root())?);
        let files = source.discover_files()?;
        let stored = self.index.file_baseline_paths()?;
        let present: HashSet<_> = files.iter().map(PageFile::relative_path).collect();
        let mut changes = stored
            .iter()
            .filter(|path| !present.contains(path.as_path()))
            .count();
        for file in &files {
            if self
                .index
                .file_baseline(file.relative_path())?
                .is_none_or(|b| b.metadata() != file.metadata())
            {
                changes += 1;
            }
        }
        let full = force
            || mode == ScanMode::ReadEveryFile
            || changes > 64
            || (stored.is_empty() && !files.is_empty())
            || !self.index.configuration_matches(source.signature())?;
        self.progress.begin(files.len());
        let mut prepared = Vec::with_capacity(files.len());
        for file in files {
            prepared.push(self.prepare_scan_file(&source, file, mode, full)?);
            self.progress.advance();
        }
        Ok(PreparedScan {
            source,
            files: prepared,
            full,
        })
    }

    fn prepare_scan_file(
        &self,
        source: &GraphSource,
        file: PageFile,
        mode: ScanMode,
        full: bool,
    ) -> Result<PreparedFile, EngineError> {
        let stored = self.index.file_baseline(file.relative_path())?;
        if let Some(baseline) = stored.filter(|b| {
            !self.skip_unreadable_pages
                && !full
                && mode == ScanMode::TrustStat
                && b.metadata() == file.metadata()
        }) {
            return Ok(PreparedFile {
                file,
                baseline: Some(baseline),
                projection: None,
            });
        }
        let Some(text) = self.read_page_for_projection(&file)? else {
            return Ok(PreparedFile {
                file,
                baseline: None,
                projection: None,
            });
        };
        let baseline = baseline_for(file.metadata(), &text);
        let projection =
            if full || stored.is_none_or(|b| b.content_hash() != baseline.content_hash()) {
                Some(PreparedPage::project_with_journal_titles(
                    &PageDocument::parse(&text),
                    source.property_rules(),
                    |title| source.journal_title_day(title),
                )?)
            } else {
                None
            };
        Ok(PreparedFile {
            file,
            baseline: Some(baseline),
            projection,
        })
    }

    pub(super) fn refresh_index(&mut self) -> Result<(), EngineError> {
        if self.index.reopen_if_published()? {
            *super::pool::lock(&self.fact_pages) = Default::default();
            self.source = Arc::new(GraphSource::open(self.source.root())?);
            if self.read_coordinator.is_none()
                && self.index.configuration_matches(self.source.signature())?
            {
                self.scan_state.index_reopened(&self.source);
            }
        }
        Ok(())
    }

    fn build_shadow(&mut self, prepared: &mut PreparedScan) -> Result<Shadow, EngineError> {
        let mut shadow = self.index.shadow()?;
        let changed = !shadow
            .database()?
            .configuration_matches(prepared.source.signature())?;
        if changed {
            shadow.database()?.snapshot_shadow_identities()?;
        }
        let present: HashSet<_> = prepared
            .files
            .iter()
            .filter(|p| p.baseline.is_some())
            .map(|p| p.file.relative_path().to_owned())
            .collect();
        let removed: Vec<_> = shadow
            .database()?
            .file_baseline_paths()?
            .into_iter()
            .filter(|p| !present.contains(p))
            .collect();
        let mut pages: Vec<_> = prepared
            .files
            .iter_mut()
            .filter_map(PreparedFile::take_page)
            .collect();
        #[cfg(test)]
        if let Some((ready, resume)) = self.test_shadow_build.take() {
            ready.send(()).expect("shadow test waiting");
            resume.recv().expect("shadow test resumes");
        }
        shadow
            .database()?
            .commit_full_scan(changed, removed, &mut pages)?;
        if changed {
            shadow.database()?.restore_shadow_identities()?;
        }
        shadow.sync()?;
        Ok(shadow)
    }

    fn publish_shadow(
        &mut self,
        prepared: PreparedScan,
        mut shadow: Shadow,
        remaining: &mut usize,
        started: std::time::SystemTime,
    ) -> Result<bool, EngineError> {
        let mut observed: HashMap<_, _> = prepared
            .files
            .iter()
            .map(|p| (p.file.relative_path().to_owned(), p.file.metadata()))
            .collect();
        let mut skipped: BTreeSet<_> = prepared
            .files
            .iter()
            .filter(|p| p.baseline.is_none())
            .map(|p| p.file.relative_path().to_owned())
            .collect();
        let unprojected = shadow.database()?.unprojected_files()?;
        let has_duplicates = !unprojected.is_empty();
        skipped.extend(unprojected);
        let mut observed_entries: Vec<_> = observed
            .iter()
            .map(|(path, metadata)| (path.clone(), *metadata))
            .collect();
        let mut touched = HashSet::new();
        while *remaining > 0 {
            *remaining -= 1;
            self.refresh_index()?;
            let live = self.index.metadata()?;
            if live.instance_id() != shadow.database()?.metadata()?.instance_id() {
                return Ok(false);
            }
            if GraphSource::open(self.source.root())?.signature() != prepared.source.signature() {
                return Ok(false);
            }
            let delta = Self::shadow_delta(&prepared.source, &observed, &observed_entries)?;
            #[cfg(test)]
            self.pause_shadow_catchup(*remaining, CatchupStage::Applying);
            let mut updates = Vec::with_capacity(delta.changed.len());
            let mut removed = delta.removed;
            for path in &removed {
                observed.remove(path);
                skipped.remove(path);
            }
            for file in delta.changed {
                let mut file =
                    self.prepare_scan_file(&prepared.source, file, ScanMode::ReadEveryFile, true)?;
                let path = file.file.relative_path().to_owned();
                observed.insert(path.clone(), file.file.metadata());
                if let Some(page) = file.take_page() {
                    skipped.remove(&path);
                    touched.insert(path);
                    updates.push(page);
                } else {
                    skipped.insert(path.clone());
                    removed.push(path);
                }
            }
            if !removed.is_empty() || !updates.is_empty() {
                let index = shadow.database()?;
                if (has_duplicates && index.scan_vacates_title(&removed, &updates)?)
                    || index.scan_has_name_conflict(&removed, &updates)?
                {
                    return Ok(false);
                }
                index.commit_scan("", false, &removed, &updates)?;
                observed_entries = observed
                    .iter()
                    .map(|(path, metadata)| (path.clone(), *metadata))
                    .collect();
            }
            for path in &touched {
                shadow.database()?.preserve_identities(&self.index, path)?;
            }
            shadow
                .database()?
                .finish_shadow(&self.index, prepared.source.signature())?;
            shadow.sync()?;
            // The database half of publication has no lock: readers still select the old generation
            // until the pointer is swapped below. Moving these fsyncs out of the lock means the time a
            // writer waits is spent on the source verification, not on device round trips.
            shadow.prepare_publish()?;
            #[cfg(test)]
            self.pause_shadow_catchup(*remaining, CatchupStage::Verifying);
            let lock =
                WriteLock::acquire_for_scan(&self.write_lock_dir, Some(self.write_lock_wait))?;
            let deadline = Instant::now().checked_add(self.publication_budget);
            let state = Arc::clone(&self.scan_state);
            let operation = state.lock_operation();
            self.refresh_index()?;
            let latest = self.index.metadata()?;
            if latest.instance_id() != live.instance_id() || latest.revision() != live.revision() {
                drop(operation);
                drop(lock);
                continue;
            }
            if GraphSource::open(self.source.root())?.signature() != prepared.source.signature() {
                return Ok(false);
            }
            match Self::has_shadow_delta_with_budget(
                &prepared.source,
                &observed,
                &observed_entries,
                deadline,
            )? {
                ChangeCheck::Unchanged => {}
                // An incomplete sweep is not a clean one. Release the lock and let the unlocked
                // catch-up try again; never select a generation we have failed to verify.
                ChangeCheck::Changed | ChangeCheck::Indeterminate => {
                    drop(operation);
                    drop(lock);
                    continue;
                }
            }
            self.index = shadow.publish_prepared()?;
            *super::pool::lock(&self.fact_pages) = Default::default();
            self.source = prepared.source;
            self.skipped_pages = skipped;
            state.scan_finished(started, None, Some(&self.source));
            return Ok(true);
        }
        Err(EngineError::StaleIndex {
            reason: format!(
                "shadow reprojection did not stabilize within {SHADOW_CATCHUP_ROUNDS} catch-up \
                 rounds; the previous generation was retained; retry the scan"
            ),
        })
    }

    #[cfg(test)]
    fn pause_shadow_catchup(&self, remaining: usize, stage: CatchupStage) {
        if let Some(hook) = &self.test_shadow_catchup {
            let (resume, paused) = std::sync::mpsc::channel();
            hook.send((SHADOW_CATCHUP_ROUNDS - remaining, stage, resume))
                .expect("catch-up test waiting");
            paused.recv().expect("catch-up test resumes");
        }
    }

    fn has_shadow_delta(
        source: &GraphSource,
        observed: &HashMap<PathBuf, FileMetadata>,
        observed_entries: &[(std::path::PathBuf, crate::source::FileMetadata)],
    ) -> Result<bool, EngineError> {
        Ok(matches!(
            Self::has_shadow_delta_with_budget(source, observed, observed_entries, None)?,
            ChangeCheck::Changed
        ))
    }

    fn has_shadow_delta_with_budget(
        source: &GraphSource,
        observed: &HashMap<PathBuf, FileMetadata>,
        observed_entries: &[(std::path::PathBuf, crate::source::FileMetadata)],
        deadline: Option<Instant>,
    ) -> Result<ChangeCheck, EngineError> {
        Ok(source.has_changes_with_budget(
            observed_entries,
            |relative| observed.get(relative).copied(),
            deadline,
        )?)
    }

    fn shadow_delta(
        source: &GraphSource,
        observed: &HashMap<PathBuf, FileMetadata>,
        observed_entries: &[(std::path::PathBuf, crate::source::FileMetadata)],
    ) -> Result<ShadowDelta, EngineError> {
        if !Self::has_shadow_delta(source, observed, observed_entries)? {
            return Ok(ShadowDelta {
                changed: Vec::new(),
                removed: Vec::new(),
            });
        }
        let files = source.discover_files()?;
        let present: HashSet<_> = files.iter().map(|p| p.relative_path().to_owned()).collect();
        let removed: Vec<_> = observed
            .keys()
            .filter(|p| !present.contains(*p))
            .cloned()
            .collect();
        let changed = files
            .into_iter()
            .filter(|file| {
                observed
                    .get(file.relative_path())
                    .is_none_or(|metadata| *metadata != file.metadata())
            })
            .collect();
        Ok(ShadowDelta { changed, removed })
    }

    fn commit_prepared(
        &mut self,
        mut prepared: PreparedScan,
        mode: ScanMode,
    ) -> Result<bool, EngineError> {
        let changed = !self
            .index
            .configuration_matches(prepared.source.signature())?;
        if changed && !prepared.full {
            return Ok(false);
        }
        let mut present: HashSet<_> = prepared
            .files
            .iter()
            .map(|p| p.file.relative_path().to_owned())
            .collect();
        let mut removed = Vec::new();
        let mut current_paths = None;
        for path in self.index.file_baseline_paths()? {
            if !present.contains(&path) {
                match prepared.source.page_at(&path)? {
                    Some(file) => {
                        // Distinguish a concurrent creation from a stat of an old case spelling.
                        let (paths, matches_preparation) = match &mut current_paths {
                            Some(current) => current,
                            None => {
                                let paths = prepared
                                    .source
                                    .discover_files()?
                                    .into_iter()
                                    .map(|file| file.relative_path().to_owned())
                                    .collect::<HashSet<_>>();
                                let matches_preparation = paths == present;
                                current_paths.insert((paths, matches_preparation))
                            }
                        };
                        if !paths.contains(&path) {
                            if !*matches_preparation {
                                return Ok(false);
                            }
                            removed.push(path);
                            continue;
                        }
                        present.insert(path);
                        prepared.files.push(self.prepare_scan_file(
                            &prepared.source,
                            file,
                            mode,
                            changed,
                        )?);
                    }
                    None => removed.push(path),
                }
            }
        }
        let mut updates = Vec::new();
        let mut skipped = BTreeSet::new();
        for mut file in prepared.files {
            let Some(fresh) = prepared.source.page_at(file.file.relative_path())? else {
                removed.push(file.file.relative_path().to_owned());
                continue;
            };
            if fresh.metadata() != file.file.metadata() {
                file = self.prepare_scan_file(&prepared.source, fresh, mode, changed)?;
            }
            let Some(baseline) = file.baseline else {
                let path = file.file.relative_path().to_owned();
                skipped.insert(path.clone());
                removed.push(path);
                continue;
            };
            let stored = self.index.file_baseline(file.file.relative_path())?;
            if !changed
                && mode == ScanMode::TrustStat
                && stored.is_some_and(|b| {
                    b.metadata() == file.file.metadata()
                        && (!self.skip_unreadable_pages
                            || b.content_hash() == baseline.content_hash())
                })
            {
                continue;
            }
            if !changed && stored.is_some_and(|b| b.content_hash() == baseline.content_hash()) {
                file.projection = None;
            } else if file.projection.is_none() {
                return Ok(false);
            }
            updates.push(ScanPage {
                path: file.file.relative_path().to_owned(),
                name: file.file.name().to_owned(),
                date: file.file.journal_date(),
                baseline,
                projection: file.projection,
            });
        }
        let unprojected = self.index.unprojected_files()?;
        if (!unprojected.is_empty() && self.index.scan_vacates_title(&removed, &updates)?)
            || self.index.scan_has_name_conflict(&removed, &updates)?
        {
            return Ok(false);
        }
        skipped.extend(
            unprojected
                .into_iter()
                .filter(|path| present.contains(path)),
        );
        for page in &updates {
            if page.projection.is_some() {
                skipped.remove(&page.path);
            }
        }
        self.index
            .commit_scan(prepared.source.signature(), changed, &removed, &updates)?;
        self.source = prepared.source;
        self.skipped_pages = skipped;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime};

    use crate::engine::OpenOptions;

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            // A serial, not a timestamp: `SystemTime::now` repeats across threads within one clock
            // tick, and two of this module's tests sharing a directory delete each other's index.
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "graph-prepared-scan-{}-{serial}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(path.join("pages")).expect("pages");
            fs::create_dir_all(path.join("logseq")).expect("config directory");
            fs::write(path.join("pages/alpha.md"), "- original\n").expect("page");
            Self(path)
        }

        fn open(&self) -> Graph {
            Graph::open(OpenOptions::new(&self.0, self.0.join("index.db"))).expect("graph")
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn bulk_and_late_changes_catch_up_unlocked_before_a_zero_delta_publication() {
        let fixture = Sandbox::new();
        for i in 0..256 {
            fs::write(fixture.0.join(format!("pages/bulk-{i}.md")), "- before\n")
                .expect("bulk page");
        }
        fs::write(fixture.0.join("pages/removed.md"), "- removed later\n").expect("removed page");
        let mut scanner = fixture.open();
        let mut writer = fixture.open();
        let mut reader = fixture.open();
        let (built, building) = mpsc::channel();
        let (resume, continued) = mpsc::channel();
        scanner.test_shadow_build = Some((built, continued));
        let (hook, phases) = mpsc::channel();
        scanner.test_shadow_catchup = Some(hook);
        let scan = std::thread::spawn(move || {
            scanner
                .reads(super::super::Freshness::VerifyContent)
                .metadata()
                .expect("full scan");
            scanner
        });
        building
            .recv_timeout(Duration::from_secs(10))
            .expect("shadow building");
        for i in 0..256 {
            fs::write(
                fixture.0.join(format!("pages/bulk-{i}.md")),
                "- before\n- changed during build\n",
            )
            .expect("change during build");
        }
        resume.send(()).expect("resume build");
        let mut selector = None;
        let mut writer_revision = 0;
        for (round, stage) in [
            (1, CatchupStage::Applying),
            (1, CatchupStage::Verifying),
            (2, CatchupStage::Applying),
            (2, CatchupStage::Verifying),
        ] {
            let (actual_round, actual_stage, resume) = phases
                .recv_timeout(Duration::from_secs(10))
                .expect("catch-up phase");
            assert_eq!((actual_round, actual_stage), (round, stage));
            let lock = WriteLock::acquire_for_scan(
                &scanner_lock_directory(&fixture),
                Some(Duration::ZERO),
            )
            .expect("catch-up does not hold the graph lock");
            drop(lock);
            assert_eq!(
                reader
                    .page_metadata("bulk-0")
                    .expect("old generation")
                    .present()
                    .expect("bulk page")
                    .block_count(),
                1
            );
            if (round, stage) == (1, CatchupStage::Applying) {
                writer
                    .append_block("alpha", "writer during catch-up")
                    .expect("concurrent writer completes");
                selector = Some(
                    writer
                        .index
                        .page_blocks("alpha")
                        .expect("blocks")
                        .expect("alpha")[1]
                        .selector()
                        .clone(),
                );
                writer_revision = writer.index.metadata().expect("metadata").revision();
            }
            if (round, stage) == (1, CatchupStage::Verifying) {
                for i in 0..256 {
                    fs::write(
                        fixture.0.join(format!("pages/bulk-{i}.md")),
                        "- before\n- changed during build\n- changed after catch-up\n",
                    )
                    .expect("late changes require another unlocked round");
                }
                fs::remove_file(fixture.0.join("pages/removed.md")).expect("removed");
                fs::write(fixture.0.join("pages/added.md"), "- added\n").expect("added");
            }
            resume.send(()).expect("resume catch-up");
        }
        let mut scanner = scan.join().expect("scan thread");
        assert!(scanner.index.metadata().expect("metadata").revision() > writer_revision);
        for i in 0..256 {
            assert_eq!(
                scanner
                    .page_metadata(&format!("bulk-{i}"))
                    .expect("page")
                    .present()
                    .expect("bulk")
                    .block_count(),
                3
            );
        }
        assert!(scanner
            .page_metadata("removed")
            .expect("removed")
            .present()
            .is_none());
        assert!(scanner
            .page_metadata("added")
            .expect("added")
            .present()
            .is_some());
        writer
            .update_block(
                &selector.expect("writer selector"),
                "selector survived catch-up",
            )
            .expect("concurrent writer identities survive publication");
        assert!(fs::read_to_string(fixture.0.join("pages/alpha.md"))
            .expect("alpha")
            .contains("selector survived catch-up"));
    }

    fn scanner_lock_directory(fixture: &Sandbox) -> PathBuf {
        fixture.0.canonicalize().expect("graph root")
    }

    #[test]
    fn a_live_revision_change_without_file_changes_retries_unlocked_finalization() {
        let fixture = Sandbox::new();
        let mut scanner = fixture.open();
        let mut writer = fixture.open();
        let (hook, phases) = mpsc::channel();
        scanner.test_shadow_catchup = Some(hook);
        let scan = std::thread::spawn(move || {
            scanner
                .reads(super::super::Freshness::VerifyContent)
                .metadata()
                .expect("full scan");
            scanner
        });
        let mut writer_revision = 0;
        for round in 1..=2 {
            for stage in [CatchupStage::Applying, CatchupStage::Verifying] {
                let (actual_round, actual_stage, resume) = phases
                    .recv_timeout(Duration::from_secs(10))
                    .expect("finalization phase");
                assert_eq!((actual_round, actual_stage), (round, stage));
                if (round, stage) == (1, CatchupStage::Verifying) {
                    let lock = WriteLock::acquire_for_scan(
                        &scanner_lock_directory(&fixture),
                        Some(Duration::ZERO),
                    )
                    .expect("unlocked finalization");
                    let path = std::path::Path::new("pages/alpha.md");
                    let baseline = writer
                        .index
                        .file_baseline(path)
                        .expect("baseline")
                        .expect("alpha");
                    for _ in 0..4 {
                        writer_revision = writer
                            .index
                            .replace_page_with_baseline(
                                path,
                                "alpha",
                                None,
                                &PageDocument::parse("- original\n"),
                                baseline,
                            )
                            .expect("same bytes, higher live revision")
                            .revision();
                    }
                    drop(lock);
                }
                resume.send(()).expect("resume finalization");
            }
        }
        let scanner = scan.join().expect("scan thread");
        assert!(scanner.index.metadata().expect("metadata").revision() > writer_revision);
    }

    #[test]
    fn continuous_changes_exhaust_catch_up_without_publishing_or_holding_the_lock() {
        let fixture = Sandbox::new();
        let mut scanner = fixture.open();
        let original_path = scanner.index.storage_path().expect("storage").to_owned();
        let original_revision = scanner.index.metadata().expect("metadata").revision();
        let (hook, phases) = mpsc::channel();
        scanner.test_shadow_catchup = Some(hook);
        let scan = std::thread::spawn(move || {
            let result = scanner
                .reads(super::super::Freshness::VerifyContent)
                .metadata();
            (scanner, result)
        });
        for round in 1..=SHADOW_CATCHUP_ROUNDS {
            for stage in [CatchupStage::Applying, CatchupStage::Verifying] {
                let (actual_round, actual_stage, resume) = phases
                    .recv_timeout(Duration::from_secs(10))
                    .expect("bounded round");
                assert_eq!((actual_round, actual_stage), (round, stage));
                if stage == CatchupStage::Verifying {
                    fs::write(
                        fixture.0.join("pages/alpha.md"),
                        format!("- {}\n", "keeps changing ".repeat(round)),
                    )
                    .expect("never stable");
                }
                resume.send(()).expect("resume");
            }
        }
        let (mut scanner, result) = scan.join().expect("scan thread");
        assert!(
            matches!(result, Err(EngineError::StaleIndex { reason }) if reason.contains("8 catch-up rounds"))
        );
        assert_eq!(scanner.index.storage_path(), Some(original_path.as_path()));
        assert_eq!(
            scanner.index.metadata().expect("metadata").revision(),
            original_revision
        );
        assert_eq!(
            scanner
                .index
                .page_blocks("alpha")
                .expect("blocks")
                .expect("alpha")
                .len(),
            1
        );
        assert!(
            scanner.metadata().is_err(),
            "failed scan refuses default reads"
        );
        let lock =
            WriteLock::acquire_for_scan(&scanner_lock_directory(&fixture), Some(Duration::ZERO))
                .expect("failure releases the graph lock");
        drop(lock);
        scanner.test_shadow_catchup = None;
        scanner.rescan().expect("retry succeeds after edits stop");
    }

    #[test]
    fn publication_budget_expires_without_publishing_or_holding_the_lock() {
        let fixture = Sandbox::new();
        let mut graph = fixture.open();
        // An expired budget is set after opening: opening itself runs a scan, and the point here is
        // the publication at the end of a later reprojection, not the startup one.
        graph.publication_budget = Duration::ZERO;
        let original_path = graph.index.storage_path().expect("storage").to_owned();
        let original_revision = graph.index.metadata().expect("metadata").revision();

        let result = graph
            .reads(super::super::Freshness::VerifyContent)
            .metadata();
        assert!(
            matches!(result, Err(EngineError::StaleIndex { reason }) if reason.contains("8 catch-up rounds")),
            "an expired budget must exhaust catch-up instead of publishing an unverified generation"
        );
        assert_eq!(graph.index.storage_path(), Some(original_path.as_path()));
        assert_eq!(
            graph.index.metadata().expect("metadata").revision(),
            original_revision
        );
        assert!(
            graph.metadata().is_err(),
            "failed scan refuses default reads"
        );

        let lock = WriteLock::acquire_for_scan(&graph.write_lock_dir, Some(Duration::ZERO))
            .expect("failed scan releases the graph lock");
        drop(lock);

        drop(graph);
        let mut graph = fixture.open();
        graph.rescan().expect("retry succeeds with a normal budget");
    }

    #[test]
    fn writes_complete_during_prepare_and_are_reverified_before_publication() {
        for config in [false, true] {
            let fixture = Sandbox::new();
            fs::write(fixture.0.join("pages/beta.md"), "- removed later\n").expect("beta");
            let mut scanner = fixture.open();
            let mut writer = fixture.open();
            let generation = scanner.index.storage_path().expect("generation").to_owned();
            fs::write(fixture.0.join("pages/alpha.md"), "- edited before scan\n")
                .expect("outside edit");
            if config {
                fs::write(
                    fixture.0.join("logseq/config.edn"),
                    "{:journal/page-title-format \"yyyy-MM-dd\"}",
                )
                .expect("configuration change");
            }
            let (ready, prepared) = mpsc::channel();
            let (resume, continued) = mpsc::channel();
            scanner.test_scan_prepare = Some((ready, continued));
            let scan = std::thread::spawn(move || {
                scanner.rescan().expect("scan");
                scanner
            });
            prepared
                .recv_timeout(Duration::from_secs(5))
                .expect("prepare reached without graph lock");
            writer
                .append_block("alpha", "written during prepare")
                .expect("write must finish before scan resumes");
            writer
                .create_page("new page")
                .expect("new indexed path survives sweep");
            let alpha = fixture.0.join("pages/alpha.md");
            let mut text = fs::read_to_string(&alpha).expect("written page");
            text.push_str("- external edit after prepare\n");
            fs::write(alpha, text).expect("changed file needs reparse before publication");
            fs::remove_file(fixture.0.join("pages/beta.md"))
                .expect("file disappears after prepare");
            if config {
                fs::write(
                    fixture.0.join("logseq/config.edn"),
                    "{:journal/page-title-format \"yyyy/MM/dd\"}",
                )
                .expect("configuration changes again");
            }
            resume.send(()).expect("resume");
            let mut scanner = scan.join().expect("scanner thread");
            if !config {
                assert_eq!(scanner.index.storage_path(), Some(generation.as_path()));
            }
            assert_eq!(
                scanner
                    .page_metadata("alpha")
                    .expect("metadata")
                    .present()
                    .expect("alpha")
                    .block_count(),
                3
            );
            assert!(scanner
                .page_metadata("new page")
                .expect("metadata")
                .present()
                .is_some());
            assert!(scanner
                .page_metadata("beta")
                .expect("metadata")
                .present()
                .is_none());
            let current = GraphSource::open(&fixture.0).expect("current configuration");
            assert!(scanner
                .index
                .configuration_matches(current.signature())
                .expect("signature"));
        }
    }

    #[test]
    fn publication_repairs_another_handles_failed_generation() {
        let fixture = Sandbox::new();
        let mut scanner = fixture.open();
        let mut reader = fixture.open();
        reader.scan_state.scan_finished(
            SystemTime::now(),
            Some("old generation failed".to_owned()),
            None,
        );
        assert!(reader.metadata().is_err());
        scanner
            .reads(crate::engine::Freshness::VerifyContent)
            .metadata()
            .expect("publish");
        assert!(reader.metadata().is_ok());
    }

    #[test]
    fn durable_selector_fallback_builds_without_excluding_another_write() {
        let fixture = Sandbox::new();
        let mut scanner = fixture.open();
        let mut writer = fixture.open();
        fs::write(
            fixture.0.join("pages/late.md"),
            "- target\n  id:: 11111111-2222-4333-8444-555555555555\n",
        )
        .expect("unindexed durable block");
        let selector = crate::domain::BlockSelector::Durable(
            "11111111-2222-4333-8444-555555555555".parse().expect("id"),
        );
        let (ready, building) = mpsc::channel();
        let (resume, continued) = mpsc::channel();
        scanner.test_shadow_build = Some((ready, continued));
        let scan = std::thread::spawn(move || {
            scanner
                .update_block(&selector, "found through shadow fallback")
                .expect("write durable target");
            scanner
        });
        building
            .recv_timeout(Duration::from_secs(5))
            .expect("fallback building outside lock");
        writer
            .append_block("alpha", "concurrent writer")
            .expect("fallback releases lock");
        resume.send(()).expect("resume");
        let mut scanner = scan.join().expect("fallback");
        assert_eq!(
            scanner
                .page_metadata("alpha")
                .expect("page")
                .present()
                .expect("alpha")
                .block_count(),
            2
        );
        assert!(fs::read_to_string(fixture.0.join("pages/late.md"))
            .expect("file")
            .contains("found through shadow fallback"));
    }

    #[test]
    fn configuration_reprojection_preserves_unchanged_byte_selectors() {
        let fixture = Sandbox::new();
        let mut scanner = fixture.open();
        let mut writer = fixture.open();
        let selector = writer
            .index
            .page_blocks("alpha")
            .expect("blocks")
            .expect("alpha")[0]
            .selector()
            .clone();
        fs::write(
            fixture.0.join("logseq/config.edn"),
            "{:journal/page-title-format \"yyyy-MM-dd\"}",
        )
        .expect("config");
        scanner.rescan().expect("configuration shadow publication");
        writer
            .update_block(
                &selector,
                "unchanged-byte identity survives configuration publication",
            )
            .expect("selector survives");
    }

    #[test]
    fn readers_racing_publication_only_see_complete_generations() {
        let fixture = Sandbox::new();
        let mut scanner = fixture.open();
        let mut reader = fixture.open();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished = Arc::clone(&stop);
        let reading = std::thread::spawn(move || {
            let mut previous = 0;
            while !finished.load(std::sync::atomic::Ordering::Acquire) {
                let page = reader.page_metadata("alpha").expect("concurrent reader");
                assert!(page.meta().revision() >= previous);
                previous = page.meta().revision();
                assert_eq!(page.present().expect("complete page").block_count(), 1);
            }
        });
        for _ in 0..8 {
            scanner.scan(ScanMode::ReadEveryFile).expect("publish");
        }
        stop.store(true, std::sync::atomic::Ordering::Release);
        reading.join().expect("reader");
    }

    #[test]
    fn shadow_build_keeps_readers_consistent_and_reopens_every_handle_after_publication() {
        let fixture = Sandbox::new();
        let mut scanner = fixture.open();
        let mut reader = fixture.open();
        let mut writer = fixture.open();
        let mut idle_writer = fixture.open();
        let before = reader.metadata().expect("metadata").into_value();
        let original_file = reader.index.storage_path().expect("file").to_owned();
        let (ready, building) = mpsc::channel();
        let (resume, continued) = mpsc::channel();
        scanner.test_shadow_build = Some((ready, continued));
        let scan = std::thread::spawn(move || {
            scanner.scan(ScanMode::ReadEveryFile).expect("shadow scan");
            scanner
        });
        building
            .recv_timeout(Duration::from_secs(5))
            .expect("shadow built snapshot outside lock");
        assert_eq!(
            reader
                .page_metadata("alpha")
                .expect("old consistent page")
                .present()
                .expect("alpha")
                .block_count(),
            1
        );
        assert_eq!(reader.index.storage_path(), Some(original_file.as_path()));
        writer
            .append_block("alpha", "concurrent write")
            .expect("write while building");
        writer
            .create_page("added during build")
            .expect("added file");
        fs::write(
            fixture.0.join("pages/external.md"),
            "- added without index\n",
        )
        .expect("outside file");
        let written = writer.metadata().expect("writer revision").into_value();
        let base = writer
            .page_snapshot("alpha")
            .expect("snapshot")
            .present()
            .expect("alpha")
            .version()
            .clone();
        let selector = writer
            .index
            .page_blocks("alpha")
            .expect("blocks")
            .expect("alpha")[1]
            .selector()
            .clone();
        resume.send(()).expect("continue");
        let mut scanner = scan.join().expect("scanner");
        let published = reader.metadata().expect("reader reopens").into_value();
        assert_eq!(published.instance_id(), before.instance_id());
        assert!(published.revision() > written.revision());
        assert_ne!(reader.index.storage_path(), Some(original_file.as_path()));
        assert_eq!(
            reader
                .page_metadata("alpha")
                .expect("new consistent page")
                .present()
                .expect("alpha")
                .block_count(),
            2
        );
        assert!(reader
            .page_metadata("external")
            .expect("new external file")
            .present()
            .is_some());
        assert!(reader
            .page_metadata("added during build")
            .expect("new indexed file")
            .present()
            .is_some());
        let commit = crate::domain::PageCommit::new("alpha", base, vec![]);
        idle_writer
            .commit_page(&commit)
            .expect("unchanged file version survives a higher index revision");
        writer
            .update_block(&selector, "identity survives the concurrent publish")
            .expect("concurrent writer selector survives");
        idle_writer
            .append_block("alpha", "idle handle writes into new generation")
            .expect("idle writer reopens");
        scanner.refresh_index().expect("reopen");
        assert_eq!(
            scanner
                .index
                .page_metadata("alpha")
                .expect("metadata")
                .expect("alpha")
                .block_count(),
            3
        );
    }

    #[test]
    fn a_failed_batch_keeps_the_previous_rows_revision_and_signature() {
        let fixture = Sandbox::new();
        let mut scanner = fixture.open();
        let revision = scanner.index.metadata().expect("metadata").revision();
        fs::write(fixture.0.join("pages/alpha.md"), "- changed\n- second\n").expect("edit");
        fs::write(
            fixture.0.join("logseq/config.edn"),
            "{:journal/page-title-format \"yyyy-MM-dd\"}",
        )
        .expect("configuration");
        scanner
            .index
            .install_test_replacement_trigger()
            .expect("reject SQLite insert");
        assert!(scanner.rescan().is_err());
        assert_eq!(
            scanner.index.metadata().expect("metadata").revision(),
            revision
        );
        assert_eq!(
            scanner
                .index
                .page_metadata("alpha")
                .expect("old page")
                .expect("alpha")
                .block_count(),
            1
        );
        let current = GraphSource::open(&fixture.0).expect("configuration");
        assert!(!scanner
            .index
            .configuration_matches(current.signature())
            .expect("unpublished signature"));
        scanner
            .index
            .drop_test_replacement_trigger()
            .expect("retry");
        scanner.rescan().expect("retry scan");
        assert_eq!(
            scanner
                .page_metadata("alpha")
                .expect("page")
                .present()
                .expect("alpha")
                .block_count(),
            2
        );
    }
}
