//! Projection of a parsed page into the derived rows the index stores.
//!
//! Projection keeps structure, content facts, and each block's own text: hierarchy, sibling order,
//! preorder position, the marker that opened the block, the text `document::facts` reconstructs from
//! the block's own lines, the properties, page refs, block refs, and tags it extracts from that
//! text, the task marker and priority that text leads with, the `id::` UUID a block states when that
//! value is a UUID, and, for a block that states none, the random ephemeral id this layer mints
//! (ADR-0012). The mint is here rather than in
//! [`ProjectedPage::project`] because that projection is a pure function of one parse and the
//! graph's property rules:
//! it is what makes the structure, the text, and the facts comparable across runs. The text is not a raw source
//! line: the marker and the block's alignment indentation are
//! removed and continuation lines are joined, so a file can rebuild it and the index stays derived
//! (ADR-0007). Source line numbers and line spans stay out of the rows, so the index never becomes a
//! second copy of the Markdown.
//!
//! Structure and text come from the same [`PageDocument`], so a page is parsed once per replacement.
//! Both walks are the same depth-first order, which is what lets a block's text and facts be
//! addressed by its preorder position.
//!
//! The walk uses an explicit stack instead of recursion, so the input depth that reaches the
//! recursion limit is a policy decision ([`MAX_BLOCK_DEPTH`](super::MAX_BLOCK_DEPTH)) rather than a
//! property of the thread stack.

use std::path::{Path, PathBuf};

use rusqlite::TransactionBehavior;

use crate::document::{BlockLineage, PageDocument, PropertyRules};
use crate::domain::{GraphMetadata, JournalDate};

mod alignment;
mod page;
mod write;

pub(crate) use alignment::{reuse_by_content, StoredIdentity};
pub(crate) use page::{ProjectedBlock, ProjectedPage};
pub(crate) use write::{
    insert_block, is_unique_violation, marker_kind, mint_ephemeral_id, parse_ephemeral,
    reusable_ephemeral_ids, reuse_by_lineage, write_block_facts, write_page_properties,
    write_prepared_page, write_prepared_page_with_ids, write_timestamps, PageWrite,
};

use super::baseline::FileBaseline;
use super::{advance_revision, baseline, IndexError, MAX_BLOCK_DEPTH};

mod incremental;

/// One internally edited page and the continuity its operation proved.
pub(crate) struct PageUpdate<'a> {
    pub(crate) path: &'a Path,
    pub(crate) fallback: &'a str,
    pub(crate) date: Option<JournalDate>,
    pub(crate) document: &'a PageDocument,
    pub(crate) baseline: FileBaseline,
    pub(crate) lineage: Option<&'a BlockLineage>,
}

impl super::Index {
    /// Replace every derived row of `name` with the page parsed into `document`.
    ///
    /// The replacement is one transaction: the previous rows are deleted, the complete new page is
    /// inserted, and the revision advances exactly once. On any error the previous rows survive.
    /// Returns the metadata of the committed revision.
    ///
    /// "Every derived row" includes the page's properties and each block's properties, page refs,
    /// block refs, and tags. They come from the document passed here, which is the one parse the
    /// caller already did: projection never re-parses, so the rows can never describe text the
    /// caller did not read.
    ///
    /// Replacement is addressed by file path. `name` is stored as written and also as
    /// `page_name_key`, which prevents distinct file paths from owning the same page.
    ///
    /// `journal_date` is the calendar day a journal is, and `None` for a regular page. It is the one
    /// input the caller has to bring: the day comes from parsing the journal's file name under the
    /// configured format, and turning a name back into a day is a naming rule this layer does not
    /// own. The two values are paired, not independent — the schema refuses a journal without a day
    /// and a page with one. A caller outside this crate that passes a mismatched pair therefore gets
    /// the constraint failure itself ([`IndexError::Sqlite`]) instead of a named error, so it has to
    /// keep "my inputs disagree" apart from a storage failure by that error alone. The projection
    /// does not check that the day matches the file name either: only the file name format in
    /// `source` can decide that, and a second opinion here could disagree with it.
    ///
    /// The stored `pages.revision` is the graph revision of the write that produced the row, not a
    /// freshness signal: a page whose file has changed since keeps that revision until it is
    /// projected again, and whether the rows still match the files is a separate question answered
    /// by the file baseline and reported through freshness (ADR-0006).
    ///
    /// `relative_path` and `baseline` are the file this projection came from and the observation of
    /// it. They are not optional: `pages.relative_path` references `file_baseline`, so a page row
    /// can only exist for a file something observed, and that column is what answers "which file
    /// holds this page" without discovering the graph again. Properties use the default rules.
    pub fn replace_page_with_baseline(
        &mut self,
        relative_path: &Path,
        name: &str,
        journal_date: Option<JournalDate>,
        document: &PageDocument,
        baseline: FileBaseline,
    ) -> Result<GraphMetadata, IndexError> {
        let page = ProjectedPage::project_with_journal_titles(
            document,
            &PropertyRules::default(),
            |_| None,
        )?;
        self.replace_prepared_page(relative_path, name, journal_date, &page, baseline)
    }

    /// Replace every derived row of `name` with the page parsed into `document`, as one page of
    /// a multi-page commit.
    ///
    /// See [`Self::replace_page_with_baseline`] for the per-page semantics this shares. The
    /// difference is the transaction this joins: the pages given here are replaced and the
    /// revision advances exactly once — for any number of
    /// pages, including one, in one commit.
    pub fn replace_pages_with_baselines(
        &mut self,
        pages: &[(
            PathBuf,
            String,
            Option<JournalDate>,
            PageDocument,
            FileBaseline,
        )],
    ) -> Result<GraphMetadata, IndexError> {
        self.replace_pages_with_rules(pages, &PropertyRules::default(), |_| None)
    }

    pub(crate) fn replace_pages_with_rules(
        &mut self,
        pages: &[(
            PathBuf,
            String,
            Option<JournalDate>,
            PageDocument,
            FileBaseline,
        )],
        rules: &PropertyRules,
        mut resolve_journal_title: impl FnMut(&str) -> Option<JournalDate>,
    ) -> Result<GraphMetadata, IndexError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let metadata = advance_revision(&tx)?;
        for (relative_path, name, journal_date, document, baseline) in pages {
            let page = ProjectedPage::project_with_journal_titles(
                document,
                rules,
                &mut resolve_journal_title,
            )?;
            let write = PageWrite {
                path: relative_path,
                fallback: name,
                date: *journal_date,
                page: &page,
                baseline: *baseline,
                revision: metadata.revision(),
                lineage: None,
            };
            write_prepared_page(&tx, &write)?;
        }
        tx.commit()?;
        Ok(metadata)
    }

    pub(crate) fn publish_rename(
        &mut self,
        old_path: &Path,
        pages: &[(
            PathBuf,
            String,
            Option<JournalDate>,
            PageDocument,
            FileBaseline,
        )],
        initial_signature: Option<&str>,
        rules: &PropertyRules,
        mut resolve_journal_title: impl FnMut(&str) -> Option<JournalDate>,
    ) -> Result<GraphMetadata, IndexError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM pages WHERE relative_path = ?1",
            [baseline::path_key(old_path)?],
        )?;
        baseline::delete(&tx, old_path)?;
        let metadata = advance_revision(&tx)?;
        for (path, fallback, date, document, baseline) in pages {
            let page = ProjectedPage::project_with_journal_titles(
                document,
                rules,
                &mut resolve_journal_title,
            )?;
            let write = PageWrite {
                path,
                fallback,
                date: *date,
                page: &page,
                baseline: *baseline,
                revision: metadata.revision(),
                lineage: None,
            };
            if initial_signature.is_none() && incremental::write(&tx, &write)? {
                continue;
            }
            write_prepared_page(&tx, &write)?;
        }
        if let Some(signature) = initial_signature {
            tx.execute(
                "UPDATE graph SET config_signature = ?1 WHERE id = 1",
                [signature],
            )?;
        }
        tx.commit()?;
        Ok(metadata)
    }
    pub(crate) fn replace_prepared_page(
        &mut self,
        relative_path: &Path,
        name: &str,
        journal_date: Option<JournalDate>,
        page: &ProjectedPage,
        baseline: FileBaseline,
    ) -> Result<GraphMetadata, IndexError> {
        // A write transaction takes the write lock up front instead of upgrading a read snapshot
        // later, which keeps the revision read and the following writes on one snapshot.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let metadata = advance_revision(&tx)?;
        let write = PageWrite {
            path: relative_path,
            fallback: name,
            date: journal_date,
            page,
            baseline,
            revision: metadata.revision(),
            lineage: None,
        };
        write_prepared_page(&tx, &write)?;
        tx.commit()?;
        Ok(metadata)
    }

    pub(crate) fn update_page_with_rules(
        &mut self,
        update: PageUpdate<'_>,
        rules: &PropertyRules,
        resolve_journal_title: impl FnMut(&str) -> Option<JournalDate>,
    ) -> Result<GraphMetadata, IndexError> {
        let PageUpdate {
            path,
            fallback,
            date,
            document,
            baseline,
            lineage,
        } = update;
        let page =
            ProjectedPage::project_with_journal_titles(document, rules, resolve_journal_title)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let metadata = advance_revision(&tx)?;
        let write = PageWrite {
            path,
            fallback,
            date,
            page: &page,
            baseline,
            revision: metadata.revision(),
            lineage,
        };
        if !incremental::write(&tx, &write)? {
            write_prepared_page(&tx, &write)?;
        }
        tx.commit()?;
        Ok(metadata)
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::{BlockMarker, EphemeralId, Priority, TaskMarker};
    use crate::index::test_support::{count, project};
    use crate::index::Index;
    use crate::source::{content_fingerprint, FileMetadata};

    use super::*;

    #[test]
    fn planning_rows_follow_their_block_through_replacement_move_deletion_and_rebuild() {
        let mut index = Index::open_in_memory().expect("in-memory index");
        let source =
            "- TODO x\n  SCHEDULED: <2024-02-29 Thu 7:00 .+1d>\n  DEADLINE: <2024-03-01 Fri>\n";
        let journal_path = Path::new("journals/2024_02_28.md");
        let date = JournalDate::new(2024, 2, 28);
        let doc = PageDocument::parse(source);
        let baseline = FileBaseline::new(
            FileMetadata::from_stored(source.len() as u64, None),
            content_fingerprint(source),
        );
        let project_journal = |index: &mut Index| {
            index
                .replace_page_with_baseline(journal_path, "Feb 28th, 2024", date, &doc, baseline)
                .expect("project journal");
        };
        let rows = |index: &Index| {
            let mut statement = index
                .conn
                .prepare(
                    "SELECT pages.relative_path, pages.journal_date, ts.kind, ts.day,
                        ts.minute_of_day, ts.repeater
                   FROM block_timestamps AS ts
                   JOIN blocks ON ts.block_id = blocks.id
                   JOIN pages ON blocks.page_id = pages.id
                  ORDER BY ts.kind",
                )
                .expect("prepare timestamps query");
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, u32>(3)?,
                        row.get::<_, Option<u16>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                })
                .expect("query timestamps")
                .collect::<rusqlite::Result<Vec<_>>>()
                .expect("timestamp rows")
        };
        let expected = |path: &str, journal_date: Option<&str>| {
            let path = path.replace('/', std::path::MAIN_SEPARATOR_STR);
            [
                (
                    path.clone(),
                    journal_date.map(str::to_owned),
                    "deadline".to_owned(),
                    20_240_301,
                    None,
                    None,
                ),
                (
                    path,
                    journal_date.map(str::to_owned),
                    "scheduled".to_owned(),
                    20_240_229,
                    Some(420),
                    Some(".+1d".to_owned()),
                ),
            ]
        };
        project_journal(&mut index);
        assert_eq!(
            rows(&index),
            expected("journals/2024_02_28.md", Some("2024-02-28"))
        );

        let replacement = "- No timestamps\n";
        index
            .replace_pages_with_baselines(&[
                (
                    journal_path.into(),
                    "Feb 28th, 2024".to_owned(),
                    date,
                    PageDocument::parse(replacement),
                    FileBaseline::new(
                        FileMetadata::from_stored(replacement.len() as u64, None),
                        content_fingerprint(replacement),
                    ),
                ),
                (
                    "pages/inbox.md".into(),
                    "inbox".to_owned(),
                    None,
                    doc.clone(),
                    baseline,
                ),
            ])
            .expect("move block to the inbox");
        assert_eq!(count(&index, "block_timestamps"), 2);
        assert_eq!(rows(&index), expected("pages/inbox.md", None));

        index.remove_page("inbox").expect("remove inbox");
        assert_eq!(count(&index, "block_timestamps"), 0);
        project_journal(&mut index);
        index.clear_derived().expect("clear projection");
        assert_eq!(count(&index, "block_timestamps"), 0);
        project(&mut index, "inbox", source).expect("rebuild inbox");
        assert_eq!(rows(&index), expected("pages/inbox.md", None));
        assert_eq!(doc.to_source(), source);
    }

    /// One projected block, as the walk over a parsed page would produce it.
    fn block(preorder: u32, text: &str) -> ProjectedBlock {
        ProjectedBlock {
            preorder,
            parent: None,
            depth: 0,
            sibling_index: preorder,
            marker: BlockMarker::Bullet,
            text: text.to_owned(),
            durable_id: None,
            task_marker: TaskMarker::leading(text),
            priority: Priority::leading_after(text, TaskMarker::leading(text)),
        }
    }

    /// Store a page with one block that holds `ephemeral_id`, and answer the index holding it.
    ///
    /// The rows are written directly because this is a test about the mint, not about the parse: one
    /// block already occupies the value the mint would produce only if the random source repeated
    /// itself, which is what the retry exists for and no test can wait for.
    fn page_holding(ephemeral_id: &EphemeralId) -> Index {
        let mut index = Index::open_in_memory().expect("in-memory index");
        let tx = index.conn.transaction().expect("write transaction");
        tx.execute(
            "INSERT INTO file_baseline (relative_path, size, modified_ns, content_hash)
             VALUES ('pages/p.md', 0, NULL, 0)",
            [],
        )
        .expect("baseline");
        tx.execute(
            "INSERT INTO pages (name, name_key, kind, relative_path, block_count, revision)
             VALUES ('p', 'p', 'page', 'pages/p.md', 1, 0)",
            [],
        )
        .expect("page");
        tx.execute(
            "INSERT INTO blocks (page_id, parent_id, preorder, depth, sibling_index,
                                 marker_kind, heading_level, text, ephemeral_id)
             VALUES (1, NULL, 0, 0, 0, 'bullet', NULL, 'a', ?1)",
            [ephemeral_id.as_str()],
        )
        .expect("block holding the value the mint is about to repeat");
        tx.commit().expect("commit the fixture");
        index
    }

    #[test]
    fn a_minted_id_that_collides_with_a_stored_one_is_minted_again() {
        // A repeated random value is the one conflict a fresh value resolves, and the UNIQUE index
        // is what turns it into a conflict instead of two blocks named by one id. Handing the insert
        // a value another row already holds is how the collision is staged without controlling the
        // random source.
        let taken = EphemeralId::parse("01234567-89ab-cdef-0123-456789abcdef").expect("valid UUID");
        let mut index = page_holding(&taken);

        let tx = index.conn.transaction().expect("write transaction");
        let stored = insert_block(
            &tx,
            1,
            None,
            &block(1, "b"),
            "bullet",
            None,
            Some(taken.clone()),
        )
        .expect("a collision on the ephemeral index is resolved by minting again");
        let ephemeral: String = tx
            .query_row(
                "SELECT ephemeral_id FROM blocks WHERE id = ?1",
                [stored],
                |row| row.get(0),
            )
            .expect("read the stored id");
        tx.commit().expect("commit");

        assert_ne!(
            ephemeral,
            taken.as_str(),
            "the row that was here keeps the value it took first"
        );
        let overwritten: String = index
            .conn
            .query_row("SELECT ephemeral_id FROM blocks WHERE id = 1", [], |row| {
                row.get(0)
            })
            .expect("read the first block's id");
        assert_eq!(overwritten, taken.as_str());
    }
}

#[cfg(test)]
#[path = "projection_facts_tests.rs"]
mod facts_tests;

#[cfg(test)]
#[path = "projection_tasks_tests.rs"]
mod tasks_tests;
