//! Turning one page's projected rows into the index's rows.
//!
//! The projection layer derives rows from a parse and this module writes them: the page row, its
//! blocks in preorder with their facts, properties, timestamps, links, claims, and the ephemeral ids
//! the blocks keep from the page they replace. Writing one page is one transaction, and the
//! identity decision it needs is asked of [`super::identity`] rather than made again here.

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, OptionalExtension, Transaction};

use crate::document::{BlockFacts, BlockLineage, Embed, Property, PropertyFacts, PropertyValue};
use crate::domain::{
    page_name_key, BlockId, BlockMarker, EphemeralId, JournalDate, Priority, TaskMarker,
};

use super::alignment::{reuse_by_content, StoredIdentity};
use super::baseline::{self, FileBaseline};
use super::page::keyed;
use super::page::{ProjectedBlock, ProjectedLinks, ProjectedPage};
use super::IndexError;
pub(crate) struct PageWrite<'a> {
    pub(crate) path: &'a Path,
    pub(crate) fallback: &'a str,
    pub(crate) date: Option<JournalDate>,
    pub(crate) page: &'a ProjectedPage,
    pub(crate) baseline: FileBaseline,
    pub(crate) revision: u64,
    pub(crate) lineage: Option<&'a BlockLineage>,
}

const PAGE_PROPERTY_INSERT: &str =
    "INSERT INTO page_properties (page_id, ordinal, key, normalized_key, value, kind, scalar_integer)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
const PAGE_PROPERTY_REF_INSERT: &str =
    "INSERT INTO page_property_refs (page_id, ordinal, member_ordinal, target_name, target_key, journal_date)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
const BLOCK_PROPERTY_INSERTS: (&str, &str) = (
    "INSERT INTO block_properties (block_id, ordinal, key, normalized_key, value, kind, scalar_integer)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    "INSERT INTO block_property_refs (block_id, ordinal, member_ordinal, target_name, target_key)
     VALUES (?1, ?2, ?3, ?4, ?5)",
);

pub(crate) fn write_page_properties(
    tx: &Transaction<'_>,
    page_id: i64,
    page: &ProjectedPage,
) -> Result<(), IndexError> {
    let mut properties = page.page_property_rows().enumerate().peekable();
    if properties.peek().is_none() {
        return Ok(());
    }
    let mut insert = tx.prepare_cached(PAGE_PROPERTY_INSERT)?;
    for (ordinal, (property, facts, targets)) in properties {
        let (kind, scalar_integer) = match &facts.value {
            PropertyValue::Text(_) => ("text", None),
            PropertyValue::Boolean(value) => ("boolean", Some(i64::from(*value))),
            PropertyValue::Number(value) => ("number", Some(*value)),
            PropertyValue::Refs(_) => ("refs", None),
        };
        insert.execute(params![
            page_id,
            ordinal as i64,
            property.key(),
            property.normalized_key(),
            property.value(),
            kind,
            scalar_integer,
        ])?;
        if !targets.is_empty() {
            let mut refs = tx.prepare_cached(PAGE_PROPERTY_REF_INSERT)?;
            for (member, (name, key, journal_date)) in targets.iter().enumerate() {
                refs.execute(params![
                    page_id,
                    ordinal as i64,
                    member as i64,
                    name,
                    key,
                    journal_date.map(|day| day.to_string()),
                ])?;
            }
        }
    }
    Ok(())
}

/// Write the property rows of one page or block.
///
/// `ordinal` is the position among the owner's property lines, so the source order and every
/// repeated key survive; "last one wins" is left to the read that asks for one key.
pub(crate) fn write_properties<'a>(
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
pub(crate) fn write_block_facts(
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

pub(crate) fn write_timestamps(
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
/// preorder. A changed internal edit carries explicit lineage; other replacements use conservative
/// content alignment ([`reuse_by_content`]), so editing one block does not expire its neighbours.
pub(crate) fn write_prepared_page(
    tx: &Transaction<'_>,
    write: &PageWrite<'_>,
) -> Result<(), IndexError> {
    write_prepared_page_with_ids(tx, write, None)
}

pub(crate) fn write_prepared_page_with_ids(
    tx: &Transaction<'_>,
    write: &PageWrite<'_>,
    previous: Option<HashMap<u32, EphemeralId>>,
) -> Result<(), IndexError> {
    let PageWrite {
        path: relative_path,
        fallback: name,
        date: journal_date,
        page,
        baseline,
        revision,
        lineage,
    } = *write;
    // Deleting the page row is the only deletion: `blocks.page_id` cascades, so the page can
    // never be removed while its blocks survive, and `blocks` in turn cascades to every fact row
    // of a block, while `pages` cascades to the page properties. Foreign key enforcement is a
    // tested invariant of `prepare`, which every open goes through.
    //
    // The row being replaced belongs to this file, even if its title changed. The unique name
    // key keeps a different file from inadvertently taking ownership.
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
            let reusable = reusable_ephemeral_ids(
                tx,
                existing,
                baseline.content_hash(),
                page.blocks(),
                lineage,
            )?;
            tx.execute("DELETE FROM pages WHERE id = ?1", [existing])?;
            reusable
        }
        None => previous.unwrap_or_default(),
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
    write_page_properties(tx, page_id, page)?;
    super::super::identity::write_claims(tx, page_id, name, page)?;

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
pub(crate) fn insert_block(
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
pub(crate) fn is_unique_violation(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(status, _)
            if status.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    )
}

/// One random ephemeral id.
///
/// The bytes come from the operating system's random source rather than from anything about the
/// block, which is what makes a stale id unable to name a block by construction: there is no
/// function of position or revision that could recompute it (ADR-0009, ADR-0012). A system that
/// cannot provide random bytes cannot mint identity, so it is reported instead of guessed.
pub(crate) fn mint_ephemeral_id() -> Result<EphemeralId, IndexError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| IndexError::Entropy {
        reason: error.to_string(),
    })?;
    Ok(EphemeralId::from_bytes(bytes))
}

/// The `marker_kind` column and heading level one marker stores.
pub(crate) fn marker_kind(marker: BlockMarker) -> (&'static str, Option<u8>) {
    match marker {
        BlockMarker::Bullet => ("bullet", None),
        BlockMarker::Heading { level } => ("heading", Some(level)),
    }
}

/// The ephemeral ids the page's new blocks keep from its current rows.
///
/// A page whose recorded content fingerprint equals the one being stored is the same text. With no
/// lineage, or identity lineage, every block sits at the same preorder and keeps its old id. That
/// fast path keeps a no-op re-projection from expiring every selector; a non-identity lineage must
/// still run because moving identical blocks can leave the fingerprint unchanged.
///
/// A different fingerprint does not mean every block is new: explicit lineage identifies survivors
/// of an internal edit, while [`reuse_by_content`] conservatively aligns two external readings.
pub(crate) fn reusable_ephemeral_ids(
    tx: &Transaction<'_>,
    page_id: i64,
    content_hash: u64,
    blocks: &[ProjectedBlock],
    lineage: Option<&BlockLineage>,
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

    if stored_hash.map(|stored| stored as u64) == Some(content_hash)
        && lineage.is_none_or(BlockLineage::is_identity)
    {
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

    // The parent comes along as its own preorder: siblings are the unit identity is decided in, so
    // the alignment needs to know which blocks share a parent on each side.
    let mut statement = tx.prepare(
        "SELECT child.preorder, parent.preorder, child.marker_kind, child.heading_level,
                child.text, child.durable_id, child.ephemeral_id
           FROM blocks AS child
           LEFT JOIN blocks AS parent ON parent.id = child.parent_id
          WHERE child.page_id = ?1
          ORDER BY child.preorder",
    )?;
    let mut rows = statement.query([page_id])?;
    let mut stored = Vec::new();
    while let Some(row) = rows.next()? {
        let ephemeral: Option<String> = row.get(6)?;
        stored.push(StoredIdentity {
            preorder: row.get(0)?,
            parent: row.get(1)?,
            kind: row.get(2)?,
            level: row.get(3)?,
            text: row.get(4)?,
            durable: row.get(5)?,
            ephemeral: ephemeral.map(parse_ephemeral).transpose()?,
        });
    }
    match lineage {
        Some(lineage) => reuse_by_lineage(&stored, blocks, lineage),
        None => Ok(reuse_by_content(stored, blocks)),
    }
}

/// Reuse ids only across the continuity an internal edit explicitly proved.
///
/// Unlike external content alignment, this evidence can distinguish identical blocks and can retain
/// identity across a marker-only edit. Text edits still rotate the target's id. An invalid mapping is
/// corrupt internal evidence, not a reason to fall back to positional or textual guessing.
pub(crate) fn reuse_by_lineage(
    stored: &[StoredIdentity],
    blocks: &[ProjectedBlock],
    lineage: &BlockLineage,
) -> Result<HashMap<u32, EphemeralId>, IndexError> {
    lineage
        .validate(stored.len(), blocks.len())
        .map_err(|error| IndexError::CorruptRow {
            column: "blocks.preorder",
            value: format!("invalid internal block lineage: {error}"),
        })?;
    let mut reusable = HashMap::new();
    for (expected, old) in stored.iter().enumerate() {
        if old.preorder != expected as u32 {
            return Err(IndexError::CorruptRow {
                column: "blocks.preorder",
                value: format!("expected {expected}, stored {}", old.preorder),
            });
        }
        let Some(new) = lineage.new_preorder(old.preorder) else {
            continue;
        };
        let block = &blocks[new as usize];
        if block.durable_id.is_none() && block.text == old.text {
            if let Some(id) = &old.ephemeral {
                reusable.insert(block.preorder, id.clone());
            }
        }
    }
    Ok(reusable)
}

/// One stored `blocks.ephemeral_id`, or the corrupt-row error that names the column.
pub(crate) fn parse_ephemeral(stored: String) -> Result<EphemeralId, IndexError> {
    EphemeralId::parse(&stored).map_err(|_| IndexError::CorruptRow {
        column: "blocks.ephemeral_id",
        value: stored,
    })
}
