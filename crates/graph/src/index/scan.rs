//! Batch scan commits, retaining one revision advance per replaced or removed page.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, TransactionBehavior};

use crate::domain::{page_name_key, JournalDate};

use super::projection::{
    reusable_ephemeral_ids, write_prepared_page_with_ids, PageWrite, ProjectedPage,
};
use super::{advance_revision, baseline, FileBaseline, Index, IndexError};

#[derive(Debug)]
pub(crate) struct ScanPage {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) date: Option<JournalDate>,
    pub(crate) baseline: FileBaseline,
    pub(crate) projection: Option<ProjectedPage>,
}

impl ScanPage {
    fn page_name(&self) -> Option<&str> {
        self.projection.as_ref().map(|page| page.name(&self.name))
    }
}

pub(crate) fn scan_path_order(a: &Path, b: &Path) -> std::cmp::Ordering {
    fn priority(path: &Path) -> u8 {
        if path.starts_with("journals") {
            0
        } else if path.to_string_lossy().contains("contents.") {
            1
        } else {
            2
        }
    }
    let order = priority(a);
    order
        .cmp(&priority(b))
        .then_with(|| if order == 0 { b.cmp(a) } else { a.cmp(b) })
}

impl Index {
    pub(crate) fn has_unprojected_files(&self) -> Result<bool, IndexError> {
        Ok(self.conn.query_row(
            "SELECT (SELECT count(*) FROM file_baseline) > (SELECT count(*) FROM pages)",
            [],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn scan_has_name_conflict(
        &self,
        removed: &[PathBuf],
        pages: &[ScanPage],
    ) -> Result<bool, IndexError> {
        let removed: HashSet<_> = removed.iter().collect();
        let mut names = HashSet::new();
        for page in pages {
            if let Some(name) = page.page_name() {
                if !names.insert(page_name_key(name))
                    || self
                        .page_file(name)?
                        .is_some_and(|owner| owner != page.path && !removed.contains(&owner))
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(crate) fn scan_vacates_title(
        &self,
        removed: &[PathBuf],
        pages: &[ScanPage],
    ) -> Result<bool, IndexError> {
        for path in removed {
            if self.page_name_for_path(path)?.is_some() {
                return Ok(true);
            }
        }
        for page in pages {
            if let Some(name) = page.page_name() {
                if self
                    .page_name_for_path(&page.path)?
                    .is_some_and(|old| page_name_key(&old) != page_name_key(name))
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(crate) fn commit_full_scan(
        &mut self,
        clear: bool,
        mut removed: Vec<PathBuf>,
        pages: &mut [ScanPage],
    ) -> Result<(), IndexError> {
        // Logseq parses journals in reverse path order, then contents pages, then other pages
        // in path order. The first file with an effective title owns it.
        pages.sort_unstable_by(|a, b| scan_path_order(&a.path, &b.path));
        let mut names = HashSet::with_capacity(pages.len());
        for page in pages.iter_mut() {
            let Some(name) = page.page_name() else {
                continue;
            };
            if !names.insert(page_name_key(name)) {
                if !clear {
                    removed.push(page.path.clone());
                }
                page.projection = None;
            } else if !clear {
                // Vacate old owners before any replacement so swaps and chains cannot collide
                // with the old title of a file that is also changing in this batch.
                if let Some(owner) = self.page_file(name)?.filter(|owner| *owner != page.path) {
                    removed.push(owner);
                }
            }
        }
        self.commit_scan("", clear, &removed, pages)
    }

    pub(crate) fn unprojected_files(&self) -> Result<Vec<PathBuf>, IndexError> {
        if !self.has_unprojected_files()? {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT relative_path FROM file_baseline
              WHERE NOT EXISTS (SELECT 1 FROM pages WHERE pages.relative_path = file_baseline.relative_path)",
        )?;
        let paths = stmt.query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?;
        Ok(paths.collect::<Result<_, _>>()?)
    }

    pub(crate) fn snapshot_shadow_identities(&self) -> Result<(), IndexError> {
        self.conn.execute_batch("CREATE TEMP TABLE shadow_identity AS SELECT p.relative_path, b.preorder, b.ephemeral_id, f.content_hash FROM blocks b JOIN pages p ON p.id = b.page_id JOIN file_baseline f ON f.relative_path = p.relative_path WHERE b.ephemeral_id IS NOT NULL")?;
        Ok(())
    }

    pub(crate) fn restore_shadow_identities(&mut self) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        tx.execute("UPDATE blocks AS b SET ephemeral_id = s.ephemeral_id FROM pages p JOIN file_baseline f ON f.relative_path = p.relative_path JOIN shadow_identity s ON s.relative_path = p.relative_path AND s.content_hash = f.content_hash WHERE b.page_id = p.id AND b.preorder = s.preorder AND b.ephemeral_id IS NOT NULL", [])?;
        tx.execute_batch("DROP TABLE shadow_identity")?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn finish_shadow(
        &mut self,
        live: &Index,
        signature: &str,
    ) -> Result<(), IndexError> {
        let latest = live.metadata()?;
        let next = latest
            .revision()
            .checked_add(1)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or_else(|| IndexError::CorruptRow {
                column: "graph.revision",
                value: "revision exhausted".to_owned(),
            })?;
        let tx = self.conn.transaction()?;
        tx.execute("UPDATE pages SET revision = ?1 WHERE revision < ?1", [next])?;
        tx.execute("UPDATE graph SET instance_id = ?1, revision = max(revision, ?2), config_signature = ?3 WHERE id = 1", rusqlite::params![latest.instance_id(), next, signature])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn preserve_identities(
        &mut self,
        live: &Index,
        path: &std::path::Path,
    ) -> Result<(), IndexError> {
        let Some(baseline) = self.file_baseline(path)? else {
            return Ok(());
        };
        if live
            .file_baseline(path)?
            .is_none_or(|other| other.content_hash() != baseline.content_hash())
        {
            return Ok(());
        }
        let path = baseline::path_key(path)?;
        let mut select = live.conn.prepare_cached("SELECT b.preorder, b.ephemeral_id FROM blocks b JOIN pages p ON p.id = b.page_id WHERE p.relative_path = ?1 AND b.ephemeral_id IS NOT NULL")?;
        let rows = select.query_map([&path], |row| {
            Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?))
        })?;
        let tx = self.conn.transaction()?;
        for row in rows {
            let (preorder, id) = row?;
            tx.execute("UPDATE blocks SET ephemeral_id = ?1 WHERE page_id = (SELECT id FROM pages WHERE relative_path = ?2) AND preorder = ?3 AND durable_id IS NULL", rusqlite::params![id, path, preorder])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn commit_scan(
        &mut self,
        signature: &str,
        clear: bool,
        removed: &[PathBuf],
        pages: &[ScanPage],
    ) -> Result<(), IndexError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut previous_ids = HashMap::new();
        if clear {
            tx.execute_batch(
                "DROP TRIGGER block_search_insert;
                 DROP TRIGGER block_search_delete;
                 INSERT INTO block_search(block_search) VALUES ('delete-all');
                 INSERT INTO block_search_cjk(block_search_cjk) VALUES ('delete-all');",
            )?;
            let pages = tx.execute("DELETE FROM pages", [])?;
            let baselines = tx.execute("DELETE FROM file_baseline", [])?;
            if pages != 0 || baselines != 0 {
                advance_revision(&tx)?;
            }
        } else {
            if !removed.is_empty() {
                let vacated: HashSet<_> = removed.iter().collect();
                for page in pages.iter().filter(|page| vacated.contains(&page.path)) {
                    let Some(projection) = &page.projection else {
                        continue;
                    };
                    let path = baseline::path_key(&page.path)?;
                    if let Some(id) = tx
                        .prepare_cached("SELECT id FROM pages WHERE relative_path = ?1")?
                        .query_row([&path], |row| row.get(0))
                        .optional()?
                    {
                        previous_ids.insert(
                            &page.path,
                            reusable_ephemeral_ids(
                                &tx,
                                id,
                                page.baseline.content_hash(),
                                projection.blocks(),
                                None,
                            )?,
                        );
                    }
                }
            }
            for path in removed {
                let path = baseline::path_key(path)?;
                if tx.execute("DELETE FROM pages WHERE relative_path = ?1", [&path])? != 0 {
                    advance_revision(&tx)?;
                }
                tx.execute(
                    "DELETE FROM file_baseline WHERE relative_path = ?1",
                    [&path],
                )?;
            }
        }
        for page in pages {
            if let Some(projection) = &page.projection {
                let metadata = advance_revision(&tx)?;
                let write = PageWrite {
                    path: &page.path,
                    fallback: &page.name,
                    date: page.date,
                    page: projection,
                    baseline: page.baseline,
                    revision: metadata.revision(),
                    lineage: None,
                };
                write_prepared_page_with_ids(&tx, &write, previous_ids.remove(&page.path))?;
            } else {
                baseline::write(&tx, &page.path, page.baseline)?;
            }
        }
        if clear {
            // FTS5 flushes pending terms at statement savepoints. In a full replacement, one
            // statement per search index can accumulate terms across blocks instead.
            tx.execute_batch(
                "INSERT INTO block_search(rowid, text)
                     SELECT id, search_key(text) FROM blocks ORDER BY id;
                 INSERT INTO block_search_cjk(rowid, text)
                     SELECT id, search_cjk_tokens(text) FROM blocks ORDER BY id;",
            )?;
            tx.execute_batch(super::schema::SEARCH_PROJECTION_TRIGGERS)?;
        }
        tx.execute(
            "UPDATE graph SET config_signature = ?1 WHERE id = 1",
            [signature],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::PageDocument;
    use crate::source::{content_fingerprint, FileMetadata};

    fn page(name: &str, text: &str) -> ScanPage {
        ScanPage {
            path: PathBuf::from(format!("pages/{name}.md")),
            name: name.to_owned(),
            date: None,
            baseline: FileBaseline::new(
                FileMetadata::from_stored(text.len() as u64, None),
                content_fingerprint(text),
            ),
            projection: Some(
                ProjectedPage::project(&PageDocument::parse(text), &Default::default())
                    .expect("projection"),
            ),
        }
    }

    #[test]
    fn a_batch_indexes_children_under_their_own_pages_and_advances_each_revision() {
        let mut index = Index::open_in_memory().expect("index");
        let before = index.metadata().expect("metadata").revision();
        index
            .commit_scan(
                "config",
                false,
                &[],
                &[
                    page("alpha", "- TODO parent\n\t- DONE searchable child\n"),
                    page("beta", "- searchable root\n"),
                ],
            )
            .expect("initial batch");

        let alpha = index.page_tree("alpha").expect("tree").expect("alpha");
        let beta = index.page_tree("beta").expect("tree").expect("beta");
        assert_eq!(alpha.page().revision(), before + 1);
        assert_eq!(beta.page().revision(), before + 2);
        assert_eq!(index.metadata().expect("metadata").revision(), before + 2);
        assert_eq!(alpha.blocks()[0].children()[0].preorder(), 1);
        assert!(beta.blocks()[0].children().is_empty());

        let hits = index.search("searchable", 10).expect("search");
        let mut locations: Vec<_> = hits
            .iter()
            .map(|hit| (hit.page(), hit.preorder()))
            .collect();
        locations.sort_unstable();
        assert_eq!(locations, [("alpha", 1), ("beta", 0)]);
    }

    #[test]
    fn a_full_replacement_rebuilds_both_search_indexes_and_resumes_incremental_search() {
        let mut index = Index::open_in_memory().expect("index");
        index
            .commit_scan("before", false, &[], &[page("alpha", "- obsolete 中文\n")])
            .expect("initial batch");
        index
            .commit_scan("after", true, &[], &[page("beta", "- replacement 日本\n")])
            .expect("full replacement");
        for term in ["obsolete", "中文"] {
            assert!(index.search(term, 10).expect("search").is_empty());
        }
        for term in ["replacement", "日本"] {
            assert_eq!(index.search(term, 10).expect("search")[0].page(), "beta");
        }
        index
            .commit_scan("after", false, &[], &[page("beta", "- incremental 韓国\n")])
            .expect("incremental batch");
        for term in ["replacement", "日本"] {
            assert!(index.search(term, 10).expect("search").is_empty());
        }
        for term in ["incremental", "韓国"] {
            assert_eq!(index.search(term, 10).expect("search")[0].page(), "beta");
        }
    }

    #[test]
    fn a_late_failure_rolls_back_earlier_pages_and_the_configuration() {
        let mut index = Index::open_in_memory().expect("index");
        index
            .commit_scan(
                "before",
                false,
                &[],
                &[page("alpha", "- old\n"), page("beta", "- old\n")],
            )
            .expect("initial batch");
        let revision = index.metadata().expect("metadata").revision();
        index.conn.execute_batch("CREATE TRIGGER reject_second_page BEFORE INSERT ON blocks WHEN NEW.text = 'reject' BEGIN SELECT RAISE(ABORT, 'second page rejected'); END;").expect("trigger");
        assert!(index
            .commit_scan(
                "after",
                true,
                &[],
                &[
                    page("alpha", "- new\n- second\n"),
                    page("beta", "- reject\n")
                ]
            )
            .is_err());
        assert_eq!(index.metadata().expect("metadata").revision(), revision);
        assert_eq!(
            index
                .page_metadata("alpha")
                .expect("metadata")
                .expect("alpha")
                .block_count(),
            1
        );
        assert!(index
            .configuration_matches("before")
            .expect("old signature"));
        assert!(!index.configuration_matches("after").expect("new signature"));
        assert_eq!(index.search("old", 10).expect("search").len(), 2);
    }
}
