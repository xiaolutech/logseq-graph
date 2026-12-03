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

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

use crate::document::{
    Block, BlockFacts, Embed, PageDocument, PageFacts, Property, PropertyFacts, PropertyRules,
    PropertyValue,
};
use crate::domain::{
    page_name_key, BlockId, BlockMarker, EphemeralId, GraphMetadata, JournalDate, Priority,
    TaskMarker,
};

use super::baseline::FileBaseline;
use super::{advance_revision, baseline, IndexError, MAX_BLOCK_DEPTH};

mod incremental;

/// One block of a projected page, in preorder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProjectedBlock {
    /// Depth-first position among the page's blocks, starting at zero.
    ///
    /// This is also the position of the block in [`ProjectedPage::blocks`], so a parent's position
    /// is always smaller than its children's.
    pub(super) preorder: u32,
    /// Preorder position of the parent block.
    pub(super) parent: Option<u32>,
    /// Nesting depth, starting at zero for top-level blocks.
    pub(super) depth: u32,
    /// Position among blocks that share the same parent.
    pub(super) sibling_index: u32,
    /// Marker that opened the block.
    pub(super) marker: BlockMarker,
    /// The block's own content, as [`BlockFacts::text`] reconstructs it from the same parse.
    pub(super) text: String,
    /// The `id::` UUID the block states, or `None` when it states none.
    pub(super) durable_id: Option<BlockId>,
    /// The task marker the block's text leads with, or `None` when the block is not a task.
    pub(super) task_marker: Option<TaskMarker>,
    /// The priority that sits where a priority belongs, or `None`.
    pub(super) priority: Option<Priority>,
}

/// The link facts of one block, identified the way a later reader will compare them.
///
/// `document::facts` de-duplicates a link with an ASCII-only comparison because it keeps text, not
/// identity. [`page_name_key`] is the authority on identity, so a block that writes `[[Ä]] [[ä]]`
/// produces one row here, and the first spelling is the one kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProjectedLinks {
    page_refs: Vec<(String, String)>,
    tags: Vec<(String, String)>,
}

impl ProjectedLinks {
    fn new(facts: &BlockFacts, properties: &[PropertyFacts]) -> Self {
        let content = (!properties.is_empty()).then(|| facts.content_links());
        let (page_refs, tags) = content.as_ref().map_or_else(
            || (facts.page_refs(), facts.tags()),
            |links| (links.page_refs(), links.tags()),
        );
        // The typed map uses the last property line; the oracle collects block refs from all
        // lines before building that map (logseq/og block.cljs:214–235).
        Self {
            page_refs: keyed(
                page_refs
                    .iter()
                    .chain(properties.iter().flat_map(|p| &p.refs))
                    .map(String::as_str)
                    .chain(facts.task_ref_names()),
            ),
            tags: keyed(tags.iter().map(String::as_str)),
        }
    }

    /// Page refs as `(name as written, page key)`, including property and task refs.
    pub(super) fn page_refs(&self) -> &[(String, String)] {
        &self.page_refs
    }

    /// Tags as `(name as written, page key)`, one per tag, in source order.
    pub(super) fn tags(&self) -> &[(String, String)] {
        &self.tags
    }
}

/// Pair each name with its key, dropping a later spelling of a name already present.
fn keyed<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<(String, String)> {
    let names = names.into_iter();
    let mut out: Vec<(String, String)> = Vec::with_capacity(names.size_hint().0);
    for name in names {
        let key = page_name_key(name);
        if out.iter().any(|(_, existing)| *existing == key) {
            continue;
        }
        out.push((name.to_owned(), key));
    }
    out
}

/// A page ready to be written as one unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectedPage {
    blocks: Vec<ProjectedBlock>,
    facts: PageFacts,
    links: Vec<ProjectedLinks>,
    page_properties: Vec<PropertyFacts>,
    block_properties: Vec<Vec<PropertyFacts>>,
    title: Option<String>,
}

impl ProjectedPage {
    /// Project every block of `document` into preorder rows, and extract the page's content facts.
    ///
    /// Fails with [`IndexError::TooDeep`] when the page nests deeper than the index supports.
    pub(crate) fn project(
        document: &PageDocument,
        rules: &PropertyRules,
    ) -> Result<Self, IndexError> {
        let facts = PageFacts::extract(document);
        let mut blocks = Vec::new();
        let mut pending: Vec<Pending<'_>> = Vec::new();
        push_siblings(&mut pending, document.blocks(), 0, None);

        while let Some(Pending {
            block,
            depth,
            parent,
            sibling_index,
        }) = pending.pop()
        {
            if depth > MAX_BLOCK_DEPTH {
                return Err(IndexError::TooDeep {
                    depth,
                    limit: MAX_BLOCK_DEPTH,
                });
            }

            let preorder = blocks.len() as u32;
            blocks.push(ProjectedBlock {
                preorder,
                parent,
                depth,
                sibling_index,
                marker: block.marker(),
                text: String::new(),
                durable_id: None,
                task_marker: None,
                priority: None,
            });
            push_siblings(&mut pending, block.children(), depth + 1, Some(preorder));
        }

        // Facts and structure come from the same document and walk the same tree, so a mismatch is
        // a defect in this build rather than a property of the input. Refusing the page keeps a
        // half-aligned projection out of the index instead of attaching facts to the wrong blocks.
        if facts.blocks().len() != blocks.len() {
            return Err(IndexError::CorruptRow {
                column: "document.blocks",
                value: format!(
                    "the structure walk found {} blocks but the facts cover {}",
                    blocks.len(),
                    facts.blocks().len()
                ),
            });
        }

        // The lengths agree, so each block takes the text of the fact at its own preorder. Copying
        // it here is what makes one parse feed structure, text, and facts; no step re-parses or
        // re-reads the file.
        for (block, facts) in blocks.iter_mut().zip(facts.blocks()) {
            block.text = facts.text().to_owned();
        }

        // The durable id comes from the same block facts, addressed by the same preorder. What
        // counts as an `id::` is one rule with one definition, in
        // [`BlockFacts::durable_id`](crate::document::BlockFacts::durable_id): normalized key,
        // last-one-wins, and a value that does not parse as a UUID is no id rather than an error.
        // The snapshot read calls the same function, so the column and the read cannot disagree.
        for (block, facts) in blocks.iter_mut().zip(facts.blocks()) {
            block.durable_id = facts.durable_id();
        }

        // The two leading facts come from that same text, through the one definition of each rule:
        // `BlockFacts::task_marker` calls `TaskMarker::leading` and `BlockFacts::priority` calls
        // `Priority::leading_after`, so the parser axis, a query, and this column cannot disagree
        // about whether a block is a task or at what priority. Reading them here is a read of facts
        // already extracted, not another parse of the file.
        for (block, facts) in blocks.iter_mut().zip(facts.blocks()) {
            block.task_marker = facts.task_marker();
            block.priority = facts.priority();
        }

        // Link rows are keyed here, once, so the write path stores what this layer decided instead of
        // comparing names again.
        let interpret = |properties: &[Property]| -> Vec<PropertyFacts> {
            properties
                .iter()
                .map(|property| property.interpret(rules))
                .collect()
        };
        let page_properties = interpret(facts.properties());
        let block_properties: Vec<_> = facts
            .blocks()
            .iter()
            .map(|facts| interpret(facts.properties()))
            .collect();
        let links = facts
            .blocks()
            .iter()
            .zip(&block_properties)
            .map(|(facts, properties)| ProjectedLinks::new(facts, properties))
            .collect();

        let title = PageFacts::title(facts.properties()).map(str::to_owned);
        Ok(Self {
            blocks,
            facts,
            links,
            page_properties,
            block_properties,
            title,
        })
    }

    /// Blocks in preorder.
    pub(super) fn blocks(&self) -> &[ProjectedBlock] {
        &self.blocks
    }

    /// Number of blocks in the page, at every depth.
    pub(super) fn block_count(&self) -> u32 {
        self.blocks.len() as u32
    }

    /// Page properties from the page preamble, in source order.
    pub(super) fn properties(
        &self,
    ) -> impl DoubleEndedIterator<Item = (&Property, &PropertyFacts)> {
        self.facts.properties().iter().zip(&self.page_properties)
    }

    pub(crate) fn name<'a>(&'a self, fallback: &'a str) -> &'a str {
        self.title.as_deref().unwrap_or(fallback)
    }

    /// Facts of the block at `preorder`.
    ///
    /// `preorder` must name a block of this page, which is what [`ProjectedBlock::preorder`] holds
    /// for every block the write path visits.
    pub(super) fn block_facts(&self, preorder: u32) -> &BlockFacts {
        &self.facts.blocks()[preorder as usize]
    }

    /// Keyed page refs and tags of the block at `preorder`, which must name a block of this page.
    pub(super) fn block_links(&self, preorder: u32) -> &ProjectedLinks {
        &self.links[preorder as usize]
    }
}

/// A block waiting to be emitted, with the position it must be emitted at.
struct Pending<'a> {
    block: &'a Block,
    depth: u32,
    parent: Option<u32>,
    sibling_index: u32,
}

/// Queue siblings in reverse so the stack pops them in source order.
fn push_siblings<'a>(
    pending: &mut Vec<Pending<'a>>,
    blocks: &'a [Block],
    depth: u32,
    parent: Option<u32>,
) {
    for (sibling_index, block) in blocks.iter().enumerate().rev() {
        pending.push(Pending {
            block,
            depth,
            parent,
            sibling_index: sibling_index as u32,
        });
    }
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
    /// `name` is stored as written and also as `page_name_key`, which is the page's identity: a
    /// replacement or removal addressed to another spelling of the same page acts on the same row,
    /// so the read model can never hold two pages that Logseq considers one.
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
        self.replace_page_with_rules(
            relative_path,
            name,
            journal_date,
            document,
            baseline,
            &PropertyRules::default(),
        )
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
        self.replace_pages_with_rules(pages, &PropertyRules::default())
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
    ) -> Result<GraphMetadata, IndexError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let metadata = advance_revision(&tx)?;
        for (relative_path, name, journal_date, document, baseline) in pages {
            write_prepared_page(
                &tx,
                relative_path,
                name,
                *journal_date,
                &ProjectedPage::project(document, rules)?,
                *baseline,
                metadata.revision(),
            )?;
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
            let page = ProjectedPage::project(document, rules)?;
            let write = PageWrite {
                path,
                fallback,
                date: *date,
                page: &page,
                baseline: *baseline,
                revision: metadata.revision(),
            };
            if initial_signature.is_none() && incremental::write(&tx, &write)? {
                continue;
            }
            write_prepared_page(
                &tx,
                path,
                fallback,
                *date,
                &page,
                *baseline,
                metadata.revision(),
            )?;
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
    pub(crate) fn replace_page_with_rules(
        &mut self,
        relative_path: &Path,
        name: &str,
        journal_date: Option<JournalDate>,
        document: &PageDocument,
        baseline: FileBaseline,
        rules: &PropertyRules,
    ) -> Result<GraphMetadata, IndexError> {
        // A write transaction takes the write lock up front instead of upgrading a read snapshot
        // later, which keeps the revision read and the following writes on one snapshot.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let metadata = advance_revision(&tx)?;
        write_prepared_page(
            &tx,
            relative_path,
            name,
            journal_date,
            &ProjectedPage::project(document, rules)?,
            baseline,
            metadata.revision(),
        )?;
        tx.commit()?;
        Ok(metadata)
    }

    pub(crate) fn update_page_with_rules(
        &mut self,
        path: &Path,
        fallback: &str,
        date: Option<JournalDate>,
        document: &PageDocument,
        baseline: FileBaseline,
        rules: &PropertyRules,
    ) -> Result<GraphMetadata, IndexError> {
        let page = ProjectedPage::project(document, rules)?;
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
        };
        if !incremental::write(&tx, &write)? {
            write_prepared_page(&tx, path, fallback, date, &page, baseline, write.revision)?;
        }
        tx.commit()?;
        Ok(metadata)
    }
}

struct PageWrite<'a> {
    path: &'a Path,
    fallback: &'a str,
    date: Option<JournalDate>,
    page: &'a ProjectedPage,
    baseline: FileBaseline,
    revision: u64,
}

const PAGE_PROPERTY_INSERTS: (&str, &str) = (
    "INSERT INTO page_properties (page_id, ordinal, key, normalized_key, value, kind, scalar_integer)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    "INSERT INTO page_property_refs (page_id, ordinal, member_ordinal, target_name, target_key)
     VALUES (?1, ?2, ?3, ?4, ?5)",
);
const BLOCK_PROPERTY_INSERTS: (&str, &str) = (
    "INSERT INTO block_properties (block_id, ordinal, key, normalized_key, value, kind, scalar_integer)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    "INSERT INTO block_property_refs (block_id, ordinal, member_ordinal, target_name, target_key)
     VALUES (?1, ?2, ?3, ?4, ?5)",
);

/// Write the property rows of one page or block.
///
/// `ordinal` is the position among the owner's property lines, so the source order and every
/// repeated key survive; "last one wins" is left to the read that asks for one key.
fn write_properties<'a>(
    tx: &Transaction<'_>,
    owner_id: i64,
    properties: impl Iterator<Item = (&'a Property, &'a PropertyFacts)>,
    (insert_property, insert_ref): (&str, &str),
) -> Result<(), IndexError> {
    let mut properties = properties.enumerate().peekable();
    if properties.peek().is_none() {
        return Ok(());
    }
    let mut insert = tx.prepare_cached(insert_property)?;
    for (ordinal, (property, facts)) in properties {
        let (kind, scalar_integer) = match &facts.value {
            PropertyValue::Text(_) => ("text", None),
            PropertyValue::Boolean(value) => ("boolean", Some(i64::from(*value))),
            PropertyValue::Number(value) => ("number", Some(*value)),
            PropertyValue::Refs(_) => ("refs", None),
        };
        insert.execute(params![
            owner_id,
            ordinal as i64,
            property.key(),
            property.normalized_key(),
            property.value(),
            kind,
            scalar_integer,
        ])?;
        if let PropertyValue::Refs(targets) = &facts.value {
            let mut refs = tx.prepare_cached(insert_ref)?;
            for (member, (name, key)) in keyed(targets.iter().map(String::as_str))
                .into_iter()
                .enumerate()
            {
                refs.execute(params![owner_id, ordinal as i64, member as i64, name, key])?;
            }
        }
    }
    Ok(())
}

/// Write every fact row of one block: properties, page refs, block refs, and tags.
///
fn write_block_facts(
    tx: &Transaction<'_>,
    block_id: i64,
    facts: &BlockFacts,
    links: &ProjectedLinks,
    properties: &[PropertyFacts],
    relative_path: &Path,
) -> Result<(), IndexError> {
    write_properties(
        tx,
        block_id,
        facts.properties().iter().zip(properties),
        BLOCK_PROPERTY_INSERTS,
    )?;

    write_timestamps(tx, block_id, facts)?;

    if !links.page_refs().is_empty() {
        let mut insert = tx.prepare_cached(
            "INSERT INTO page_refs (block_id, target_name, target_key) VALUES (?1, ?2, ?3)",
        )?;
        for (name, key) in links.page_refs() {
            insert.execute(params![block_id, name, key])?;
        }
    }

    if !facts.block_refs().is_empty() {
        let mut insert =
            tx.prepare_cached("INSERT INTO block_refs (block_id, target_uuid) VALUES (?1, ?2)")?;
        for uuid in facts.block_refs() {
            insert.execute(params![block_id, uuid])?;
        }
    }

    if !links.tags().is_empty() {
        let mut insert =
            tx.prepare_cached("INSERT INTO tags (block_id, name, name_key) VALUES (?1, ?2, ?3)")?;
        for (name, key) in links.tags() {
            insert.execute(params![block_id, name, key])?;
        }
    }

    write_reference_targets(tx, block_id, facts, relative_path)
}

fn write_timestamps(
    tx: &Transaction<'_>,
    block_id: i64,
    facts: &BlockFacts,
) -> Result<(), IndexError> {
    let timestamps = facts.timestamps();
    for (kind, timestamp) in [
        ("scheduled", timestamps.scheduled),
        ("deadline", timestamps.deadline),
    ] {
        if let Some(timestamp) = timestamp {
            let minute_of_day = timestamp
                .time()
                .map(|(hour, minute)| u16::from(hour) * 60 + u16::from(minute));
            tx.prepare_cached(
                "INSERT INTO block_timestamps (block_id, kind, day, minute_of_day, repeater)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                block_id,
                kind,
                timestamp.day(),
                minute_of_day,
                timestamp.repeater(),
            ])?;
        }
    }

    Ok(())
}

fn write_reference_targets(
    tx: &Transaction<'_>,
    block_id: i64,
    facts: &BlockFacts,
    relative_path: &Path,
) -> Result<(), IndexError> {
    if !facts.embeds().is_empty() {
        let mut insert = tx.prepare_cached(
            "INSERT INTO block_embeds (block_id, ordinal, kind, target) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (ordinal, embed) in facts.embeds().iter().enumerate() {
            let (kind, target) = match embed {
                Embed::Page(target) => ("page", target),
                Embed::Block(target) => ("block", target),
            };
            insert.execute(params![block_id, ordinal, kind, target])?;
        }
    }
    if !facts.assets().is_empty() {
        let mut insert = tx.prepare_cached(
            "INSERT INTO block_assets (block_id, ordinal, target) VALUES (?1, ?2, ?3)
             ON CONFLICT (block_id, target) DO NOTHING",
        )?;
        for (ordinal, destination) in facts.assets().iter().enumerate() {
            if let Some(target) = graph_asset_target(relative_path, destination) {
                insert.execute(params![block_id, ordinal, target])?;
            }
        }
    }
    Ok(())
}

fn graph_asset_target(source: &Path, destination: &str) -> Option<String> {
    let mut segments = if destination.starts_with("assets/") {
        Vec::new()
    } else {
        source
            .parent()?
            .iter()
            .map(|part| part.to_str())
            .collect::<Option<Vec<_>>>()?
    };
    for segment in destination.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment),
        }
    }
    (!segments.is_empty()).then(|| segments.join("/"))
}

/// Write one page as a unit inside an already-open transaction: delete its previous rows, record
/// the baseline of the file it was projected from, insert the new page with its facts.
///
/// This is the per-page half of [`Index::replace_page_with_baseline`] and
/// [`Index::replace_pages_with_baselines`]; the transaction and the revision advance belong to the
/// caller, so several pages can share one commit. The per-page order is the same the single-page
/// path always used, and it is forced by the constraints, not chosen: the old page row is deleted
/// first because `pages.relative_path` is UNIQUE, so two pages swapping files could not both
/// insert while both old rows stand; the baseline comes before the page row because
/// `pages.relative_path` references it; and the whole page is written before the next one begins
/// so a block's parent row key is already known when the child needs it.
///
/// `journal_date` is the day the journal's file name states, and `None` for a regular page. It is
/// passed in rather than derived here because turning a file name into a day is the journal naming
/// rule in `source`, which this layer must not repeat; the schema's CHECK refuses a day that
/// disagrees with the kind, so a caller cannot store a journal without one.
///
/// The ephemeral ids of the page are decided here too, and this is the only place either identity
/// column is written (ADR-0012): a block that states an `id::` takes none, and a block that states
/// none keeps the id its previous row held when the block's own text did not change, or takes a
/// freshly minted random one otherwise. An unchanged page is the fast path and reuses every id by
/// preorder; a changed one matches each block against the one old row that states the same text
/// ([`reuse_by_content`]), so editing one block no longer expires the ids of the others on its page.
pub(super) fn write_prepared_page(
    tx: &Transaction<'_>,
    relative_path: &Path,
    name: &str,
    journal_date: Option<JournalDate>,
    page: &ProjectedPage,
    baseline: FileBaseline,
    revision: u64,
) -> Result<(), IndexError> {
    // Deleting the page row is the only deletion: `blocks.page_id` cascades, so the page can
    // never be removed while its blocks survive, and `blocks` in turn cascades to every fact row
    // of a block, while `pages` cascades to the page properties. Foreign key enforcement is a
    // tested invariant of `prepare`, which every open goes through.
    //
    // The row is found by name key, not by spelling: `Ä` and `ä` are one page to Logseq, so
    // replacing one spelling has to replace the row the other spelling produced instead of
    // leaving the read model holding both.
    //
    // Before the deletion, and only when the page already had rows, the ephemeral ids that survive a
    // re-projection are read out: a block whose own text is unchanged is the same block, so the id
    // already minted for it is still the right answer and replacing it would expire a selector a
    // caller holds for no reason (ADR-0012). A block whose text changed mints a fresh value, and one
    // that states an `id::` has no ephemeral id at all.
    let name = page.name(name);
    let name_key = page_name_key(name);
    let relative_path = baseline::path_key(relative_path)?;
    let reusable = match tx
        .prepare_cached("SELECT id FROM pages WHERE relative_path = ?1")?
        .query_row([&relative_path], |row| row.get(0))
        .optional()?
    {
        Some(existing) => {
            let reusable =
                reusable_ephemeral_ids(tx, existing, baseline.content_hash(), page.blocks())?;
            tx.execute("DELETE FROM pages WHERE id = ?1", [existing])?;
            reusable
        }
        None => HashMap::new(),
    };

    let path = Path::new(relative_path.as_ref());
    baseline::write(tx, path, baseline)?;

    // The kind is a function of the path, and `source` owns which directories hold which kind. A path
    // outside both cannot be projected, so this reports the column rather than writing a kind no
    // reader could trust.
    let kind = crate::source::kind_of_path(path).ok_or_else(|| IndexError::CorruptRow {
        column: "pages.relative_path",
        value: relative_path.to_string(),
    })?;

    tx.prepare_cached(
        "INSERT INTO pages (name, name_key, kind, journal_date, relative_path, block_count,
                            revision)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        name,
        name_key,
        kind.as_str(),
        journal_date.map(|date| date.to_string()),
        relative_path,
        page.block_count(),
        revision,
    ])?;
    let page_id = tx.last_insert_rowid();
    write_properties(tx, page_id, page.properties(), PAGE_PROPERTY_INSERTS)?;
    super::identity::write_claims(tx, page_id, name, page)?;

    // Preorder guarantees that a parent is inserted before its children, so `block_ids`
    // already holds the row key the child needs. Facts follow the row they belong to, and are
    // addressed by the same preorder position the structure walk produced.
    let mut block_ids = Vec::with_capacity(page.blocks().len());
    for block in page.blocks() {
        let parent_id = match block.parent {
            Some(preorder) => Some(*block_ids.get(preorder as usize).ok_or(
                IndexError::CorruptRow {
                    column: "blocks.parent_id",
                    value: format!("no parent row at preorder {preorder}"),
                },
            )?),
            None => None,
        };
        let (kind, heading_level) = marker_kind(block.marker);
        // A block that states an `id::` has no ephemeral id, and one that states none takes the id
        // the reuse rule kept for it, or a minted one otherwise. The pair is the identity invariant
        // the schema enforces; this is the only place either column is written.
        let ephemeral_id = match &block.durable_id {
            Some(_) => None,
            None => Some(match reusable.get(&block.preorder) {
                Some(id) => id.clone(),
                None => mint_ephemeral_id()?,
            }),
        };
        let block_id = insert_block(
            tx,
            page_id,
            parent_id,
            block,
            kind,
            heading_level,
            ephemeral_id,
        )?;
        block_ids.push(block_id);
        write_block_facts(
            tx,
            block_id,
            page.block_facts(block.preorder),
            page.block_links(block.preorder),
            &page.block_properties[block.preorder as usize],
            path,
        )?;
    }

    Ok(())
}

/// Insert one block row and answer its row key.
///
/// `ephemeral_id` is the id the row will carry, or `None` for a block that states an `id::`. A value
/// can still collide with a row of another page, because the ids are random and the table is shared;
/// the UNIQUE index on the column is what makes that a conflict instead of two blocks named by one
/// id, and one re-mint with a fresh value is enough to resolve it — a second conflict is propagated,
/// because by then the random source or the database is broken, and retrying would loop.
fn insert_block(
    tx: &Transaction<'_>,
    page_id: i64,
    parent_id: Option<i64>,
    block: &ProjectedBlock,
    marker_kind: &str,
    heading_level: Option<u8>,
    ephemeral_id: Option<EphemeralId>,
) -> Result<i64, IndexError> {
    let mut insert = tx.prepare_cached(
        "INSERT INTO blocks (page_id, parent_id, preorder, depth, sibling_index,
                             marker_kind, heading_level, text, durable_id, ephemeral_id,
                             task_marker, priority)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?;
    let mut ephemeral_id = ephemeral_id;
    let mut minted_once = false;
    loop {
        let stored = ephemeral_id.as_ref().map(EphemeralId::as_str);
        let inserted = insert.execute(params![
            page_id,
            parent_id,
            block.preorder,
            block.depth,
            block.sibling_index,
            marker_kind,
            heading_level,
            block.text,
            block.durable_id.as_ref().map(BlockId::as_str),
            stored,
            block.task_marker.map(TaskMarker::as_str),
            block.priority.map(Priority::as_str),
        ]);
        match inserted {
            Ok(_rows) => return Ok(tx.last_insert_rowid()),
            Err(error) if !minted_once && stored.is_some() && is_unique_violation(&error) => {
                // The one conflict a row can have here that a fresh value resolves: another block
                // already holds this random id. `(page_id, preorder)` is unique by construction and
                // is not re-minted, so a violation of that one is propagated below.
                minted_once = true;
                ephemeral_id = Some(mint_ephemeral_id()?);
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Whether SQLite refused a statement because it would repeat a unique value.
///
/// The distinction matters for the one retry above: re-minting an ephemeral id can only resolve a
/// uniqueness conflict, while every other refusal — a CHECK, a foreign key, a missing table — would
/// fail again with a different random value, so it must be reported instead of retried.
fn is_unique_violation(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(status, _)
            if status.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    )
}

/// One random ephemeral id.
///
/// The bytes come from the operating system's random source rather than from anything about the
/// block, which is what makes a stale id unable to name a block by construction: there is no
/// function of position or revision that could recompute it (ADR-0009, ADR-0012). A system that
/// cannot provide random bytes cannot mint identity, so it is reported instead of guessed.
fn mint_ephemeral_id() -> Result<EphemeralId, IndexError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| IndexError::Entropy {
        reason: error.to_string(),
    })?;
    Ok(EphemeralId::from_bytes(bytes))
}

/// The `marker_kind` column and heading level one marker stores.
fn marker_kind(marker: BlockMarker) -> (&'static str, Option<u8>) {
    match marker {
        BlockMarker::Bullet => ("bullet", None),
        BlockMarker::Heading { level } => ("heading", Some(level)),
    }
}

/// The ephemeral ids the page's new blocks keep from its current rows.
///
/// A page whose recorded content fingerprint equals the one being stored is the same text, so every
/// block sits at the same preorder and the id its old row held there is still its id. That is the
/// fast path, and it is what keeps a re-projection that changes nothing from expiring every
/// ephemeral selector in the graph.
///
/// A different fingerprint does not mean every block is new: [`reuse_by_content`] decides which
/// blocks are the ones the old rows described.
fn reusable_ephemeral_ids(
    tx: &Transaction<'_>,
    page_id: i64,
    content_hash: u64,
    blocks: &[ProjectedBlock],
) -> Result<HashMap<u32, EphemeralId>, IndexError> {
    let stored_hash: Option<i64> = tx
        .query_row(
            "SELECT file_baseline.content_hash
               FROM pages
               JOIN file_baseline ON file_baseline.relative_path = pages.relative_path
              WHERE pages.id = ?1",
            [page_id],
            |row| row.get(0),
        )
        .optional()?;

    if stored_hash.map(|stored| stored as u64) == Some(content_hash) {
        let mut statement = tx.prepare(
            "SELECT preorder, ephemeral_id FROM blocks
              WHERE page_id = ?1 AND ephemeral_id IS NOT NULL",
        )?;
        let mut rows = statement.query([page_id])?;
        let mut reusable = HashMap::new();
        while let Some(row) = rows.next()? {
            let preorder: u32 = row.get(0)?;
            reusable.insert(preorder, parse_ephemeral(row.get(1)?)?);
        }
        return Ok(reusable);
    }

    let mut statement =
        tx.prepare("SELECT marker_kind, text, ephemeral_id FROM blocks WHERE page_id = ?1")?;
    let mut rows = statement.query([page_id])?;
    let mut old = Vec::new();
    while let Some(row) = rows.next()? {
        let id: Option<String> = row.get(2)?;
        old.push((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            id.map(parse_ephemeral).transpose()?,
        ));
    }
    Ok(reuse_by_content(
        old.iter()
            .map(|(kind, text, id)| (kind.as_str(), text.as_str(), id.as_ref())),
        blocks,
    ))
}

/// The ids a changed page's blocks keep from its old rows, given as `(marker_kind, text, id)`.
///
/// A block keeps the id of the one old row that states the same marker kind and own text, so the id
/// follows its block across an insert above it, a deletion near it, a move, or an edit to a
/// neighbour. A block is its own content — its children are blocks with ids of their own — so only
/// its own text changing replaces its id.
///
/// A content key that more than one block states, before or after the edit, is not an identity.
/// Which of two twins was deleted or moved cannot be read from their text, and handing a twin's id
/// to the other would let a write through it edit or delete the wrong block and its children. Every
/// block with such a key mints instead, so a held id of a twin names nothing rather than its
/// neighbour. Durable rows count towards the key too: a block that drops its `id::` next to a twin
/// is just as ambiguous.
pub(super) fn reuse_by_content<'a>(
    old: impl IntoIterator<Item = (&'a str, &'a str, Option<&'a EphemeralId>)>,
    blocks: &'a [ProjectedBlock],
) -> HashMap<u32, EphemeralId> {
    let mut previous: HashMap<(&str, &str), (usize, Option<&EphemeralId>)> = HashMap::new();
    for (kind, text, id) in old {
        previous.entry((kind, text)).or_insert((0, id)).0 += 1;
    }
    let key = |block: &'a ProjectedBlock| (marker_kind(block.marker).0, block.text.as_str());
    let mut current: HashMap<(&str, &str), usize> = HashMap::new();
    for block in blocks {
        *current.entry(key(block)).or_default() += 1;
    }
    blocks
        .iter()
        .filter(|block| block.durable_id.is_none())
        .filter_map(
            |block| match (previous.get(&key(block)), current.get(&key(block))) {
                (Some(&(1, Some(id))), Some(1)) => Some((block.preorder, id.clone())),
                _ => None,
            },
        )
        .collect()
}

/// One stored `blocks.ephemeral_id`, or the corrupt-row error that names the column.
pub(super) fn parse_ephemeral(stored: String) -> Result<EphemeralId, IndexError> {
    EphemeralId::parse(&stored).map_err(|_| IndexError::CorruptRow {
        column: "blocks.ephemeral_id",
        value: stored,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::test_support::{count, project};
    use crate::index::Index;
    use crate::source::{content_fingerprint, FileMetadata};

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
