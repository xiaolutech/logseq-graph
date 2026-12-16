use super::{
    baseline, insert_block, is_unique_violation, mint_ephemeral_id, parse_ephemeral,
    reuse_by_content, reuse_by_lineage, write_block_facts, write_page_properties, write_timestamps,
    IndexError, PageWrite, ProjectedBlock, StoredIdentity,
};
use crate::domain::{BlockMarker, EphemeralId};
use rusqlite::{params, OptionalExtension, Transaction};
use std::collections::HashMap;

struct StoredBlock {
    id: i64,
    preorder: u32,
    parent_id: Option<i64>,
    depth: u32,
    sibling: u32,
    marker: String,
    heading: Option<u8>,
    text: String,
    durable: Option<String>,
    ephemeral: Option<EphemeralId>,
}

fn marker(block: &ProjectedBlock) -> (&'static str, Option<u8>) {
    match block.marker {
        BlockMarker::Bullet => ("bullet", None),
        BlockMarker::Heading { level } => ("heading", Some(level)),
    }
}

fn matches_text(stored: &StoredBlock, block: &ProjectedBlock) -> bool {
    let (kind, heading) = marker(block);
    stored.text == block.text && stored.marker == kind && stored.heading == heading
}

/// Returns the old preorder for each new position, or refuses an ambiguous structural edit.
/// For an insertion, require an unchanged prefix and suffix of the old page. Equal-sized
/// pages can be matched by position: selector validity is decided by the file fingerprint,
/// not the correspondence between physical rows.
fn alignment(old: &[StoredBlock], new: &[ProjectedBlock]) -> Option<Vec<Option<usize>>> {
    let inserted = new.len().checked_sub(old.len())?;
    let split = if inserted == 0 {
        old.len()
    } else {
        let split = old
            .iter()
            .zip(new)
            .take_while(|(a, b)| matches_text(a, b))
            .count();
        if !old[split..]
            .iter()
            .zip(&new[split + inserted..])
            .all(|(a, b)| matches_text(a, b))
        {
            return None;
        }
        split
    };

    let mapping = (0..new.len())
        .map(|i| {
            if i < split {
                Some(i)
            } else if i < split + inserted {
                None
            } else {
                Some(i - inserted)
            }
        })
        .collect::<Vec<_>>();
    for (block, previous) in new.iter().zip(&mapping) {
        if let Some(previous) = previous {
            let stored = &old[*previous];
            let parent = block.parent.map(|p| mapping[p as usize].map(|j| old[j].id));
            if parent != stored.parent_id.map(Some) || block.depth != stored.depth {
                return None;
            }
        }
    }
    Some(mapping)
}

pub(super) fn write(tx: &Transaction<'_>, write: &PageWrite<'_>) -> Result<bool, IndexError> {
    let relative = baseline::path_key(write.path)?;
    let Some((page_id, hash)) = tx
        .prepare_cached(
            "SELECT pages.id, file_baseline.content_hash
           FROM pages JOIN file_baseline USING (relative_path)
          WHERE pages.relative_path = ?1 AND pages.name = ?2 AND pages.journal_date IS ?3",
        )?
        .query_row(
            params![
                relative,
                write.page.name(write.fallback),
                write.date.map(|day| day.to_string())
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)? as u64)),
        )
        .optional()?
    else {
        return Ok(false);
    };

    // Identical blocks can move without changing one source byte. Only an identity lineage may use
    // the unchanged-content fast path; any other explicit mapping must reach the full replacement.
    let changed = hash != write.baseline.content_hash()
        || write.lineage.is_some_and(|lineage| !lineage.is_identity());
    if changed {
        let mut stmt = tx.prepare_cached(
            "SELECT id, preorder, parent_id, depth, sibling_index, marker_kind, heading_level,
                    text, durable_id, ephemeral_id
               FROM blocks WHERE page_id = ?1 ORDER BY preorder",
        )?;
        let old = stmt
            .query_map([page_id], |row| {
                let stored = StoredBlock {
                    id: row.get(0)?,
                    preorder: row.get(1)?,
                    parent_id: row.get(2)?,
                    depth: row.get(3)?,
                    sibling: row.get(4)?,
                    marker: row.get(5)?,
                    heading: row.get(6)?,
                    text: row.get(7)?,
                    durable: row.get(8)?,
                    ephemeral: None,
                };
                Ok((stored, row.get::<_, Option<String>>(9)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|(mut stored, id)| {
                stored.ephemeral = id.map(parse_ephemeral).transpose()?;
                Ok(stored)
            })
            .collect::<Result<Vec<_>, IndexError>>()?;
        let Some(mapping) = alignment(&old, write.page.blocks()) else {
            return Ok(false);
        };
        // The old rows are read in preorder, so a row's own position is also where it sits; a parent
        // is named by the position of its row so both sides of the alignment speak of the same tree.
        let position: HashMap<i64, u32> = old
            .iter()
            .map(|stored| (stored.id, stored.preorder))
            .collect();
        let identities = old
            .iter()
            .map(|stored| StoredIdentity {
                preorder: stored.preorder,
                parent: stored.parent_id.and_then(|id| position.get(&id).copied()),
                kind: stored.marker.clone(),
                level: stored.heading,
                text: stored.text.clone(),
                durable: stored.durable.clone(),
                ephemeral: stored.ephemeral.clone(),
            })
            .collect::<Vec<_>>();
        let reusable = match write.lineage {
            Some(lineage) => reuse_by_lineage(&identities, write.page.blocks(), lineage)?,
            None => reuse_by_content(identities, write.page.blocks()),
        };
        // The delta keeps an id only on the row that already holds it. An id the reuse rule hands to
        // a block aligned with another row (a block that moved) is the full replacement's to assign,
        // so both paths answer the same ids for the same edit.
        let moved = write
            .page
            .blocks()
            .iter()
            .zip(&mapping)
            .any(|(block, previous)| {
                reusable
                    .get(&block.preorder)
                    .is_some_and(|id| previous.and_then(|j| old[j].ephemeral.as_ref()) != Some(id))
            });
        if moved {
            return Ok(false);
        }
        write_blocks(tx, write, page_id, &old, &mapping, &reusable)?;
        tx.prepare_cached("DELETE FROM page_properties WHERE page_id = ?1")?
            .execute([page_id])?;
        write_page_properties(tx, page_id, write.page)?;
        tx.prepare_cached("DELETE FROM page_claims WHERE page_id = ?1")?
            .execute([page_id])?;
        super::super::identity::write_claims(
            tx,
            page_id,
            write.page.name(write.fallback),
            write.page,
        )?;
    }

    baseline::write(tx, write.path, write.baseline)?;
    tx.prepare_cached("UPDATE pages SET block_count = ?2, revision = ?3 WHERE id = ?1")?
        .execute(params![page_id, write.page.block_count(), write.revision])?;
    Ok(true)
}

fn write_blocks(
    tx: &Transaction<'_>,
    write: &PageWrite<'_>,
    page_id: i64,
    old: &[StoredBlock],
    mapping: &[Option<usize>],
    reusable: &HashMap<u32, EphemeralId>,
) -> Result<(), IndexError> {
    let mut shifted = tx.prepare_cached("UPDATE blocks SET preorder = ?2 WHERE id = ?1")?;
    // Growing a page only moves existing positions to the right; free each destination first.
    for (i, previous) in mapping.iter().copied().enumerate().rev() {
        if let Some(previous) = previous.filter(|&previous| previous != i) {
            shifted.execute(params![old[previous].id, i])?;
        }
    }
    let mut ids = Vec::with_capacity(mapping.len());
    for (i, (block, previous)) in write.page.blocks().iter().zip(mapping).enumerate() {
        let facts = write.page.block_facts(block.preorder);
        let (kind, heading) = marker(block);
        let parent = block.parent.map(|p| ids[p as usize]);
        let stored = previous.map(|j| &old[j]);
        let id = match stored {
            Some(stored) if stored.text == block.text => {
                refresh_unchanged_block(tx, stored, block, reusable.contains_key(&block.preorder))?;
                // Planning facts also inspect raw source lines (e.g. indentation and the marker
                // line), which can differ when reconstructed block text is equal.
                if facts.may_have_planning() {
                    tx.prepare_cached("DELETE FROM block_timestamps WHERE block_id = ?1")?
                        .execute([stored.id])?;
                    write_timestamps(tx, stored.id, facts)?;
                }
                stored.id
            }
            Some(stored)
                if write
                    .page
                    .blocks()
                    .get(i + 1)
                    .is_some_and(|b| b.parent == Some(block.preorder)) =>
            {
                update_parent(tx, stored.id, block)?;
                write_facts(tx, write, block, stored.id)?;
                stored.id
            }
            _ => {
                if let Some(stored) = stored {
                    tx.prepare_cached("DELETE FROM blocks WHERE id = ?1")?
                        .execute([stored.id])?;
                }
                let ephemeral = block
                    .durable_id
                    .is_none()
                    .then(mint_ephemeral_id)
                    .transpose()?;
                let id = insert_block(tx, page_id, parent, block, kind, heading, ephemeral)?;
                write_facts(tx, write, block, id)?;
                id
            }
        };
        ids.push(id);
    }
    Ok(())
}

fn write_facts(
    tx: &Transaction<'_>,
    write: &PageWrite<'_>,
    block: &ProjectedBlock,
    id: i64,
) -> Result<(), IndexError> {
    write_block_facts(
        tx,
        id,
        write.page.block_facts(block.preorder),
        write.page.block_links(block.preorder),
        &write.page.block_properties[block.preorder as usize],
        write.path,
    )
}

fn refresh_unchanged_block(
    tx: &Transaction<'_>,
    stored: &StoredBlock,
    block: &ProjectedBlock,
    keeps_id: bool,
) -> Result<(), IndexError> {
    let (kind, heading) = marker(block);
    if stored.sibling != block.sibling_index || stored.marker != kind || stored.heading != heading {
        tx.prepare_cached(
            "UPDATE blocks SET sibling_index = ?2, marker_kind = ?3, heading_level = ?4
              WHERE id = ?1",
        )?
        .execute(params![stored.id, block.sibling_index, kind, heading])?;
    }
    if stored.ephemeral.is_some() && !keeps_id {
        update_ephemeral(
            |id| {
                tx.prepare_cached("UPDATE blocks SET ephemeral_id = ?2 WHERE id = ?1")?
                    .execute(params![stored.id, id])
            },
            true,
        )?;
    }
    Ok(())
}

fn update_parent(tx: &Transaction<'_>, id: i64, block: &ProjectedBlock) -> Result<(), IndexError> {
    for table in [
        "block_timestamps",
        "block_embeds",
        "block_assets",
        "block_properties",
        "page_refs",
        "block_refs",
        "tags",
    ] {
        tx.prepare_cached(&format!("DELETE FROM {table} WHERE block_id = ?1"))?
            .execute([id])?;
    }
    let (kind, heading) = marker(block);
    update_ephemeral(
        |ephemeral| {
            tx.prepare_cached(
                "UPDATE blocks
                SET sibling_index = ?2, marker_kind = ?3, heading_level = ?4, text = ?5,
                    task_marker = ?6, priority = ?7, durable_id = ?8, ephemeral_id = ?9
              WHERE id = ?1",
            )?
            .execute(params![
                id,
                block.sibling_index,
                kind,
                heading,
                block.text,
                block.task_marker.map(|task| task.as_str()),
                block.priority.map(|priority| priority.as_str()),
                block.durable_id.as_ref().map(|id| id.as_str()),
                ephemeral,
            ])
        },
        block.durable_id.is_none(),
    )
}

fn update_ephemeral(
    mut update: impl FnMut(Option<&str>) -> rusqlite::Result<usize>,
    mint: bool,
) -> Result<(), IndexError> {
    let ephemeral = mint.then(mint_ephemeral_id).transpose()?;
    match update(ephemeral.as_ref().map(|id| id.as_str())) {
        Err(error) if mint && is_unique_violation(&error) => {
            update(Some(mint_ephemeral_id()?.as_str()))?;
        }
        result => {
            result?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{PageDocument, PropertyRules};
    use crate::index::{test_support, FileBaseline, Index};
    use crate::source::{content_fingerprint, FileMetadata};
    use rusqlite::types::Value;
    use std::path::Path;

    const OLD: &str = "- TODO [#A] original 中文 [[Old/Path]] #first {{embed [[Embedded]]}} [asset](../assets/old.pdf) ((01234567-89ab-cdef-0123-456789abcdef))\n  SCHEDULED: <2026-12-12 Sat 10:20 +2d>\n  custom:: [[Value Old]]\n  id:: 01234567-89ab-cdef-0123-456789abcdef\n  - child [[Unchanged]]\n- last";
    const NEW: &str = "- DONE [#B] edited 日本 [[New/Path]] #second {{embed [[Other]]}} [asset](../assets/new.pdf)\n  DEADLINE: <2027-01-08 Fri>\n  custom:: [[Value New]]\n  id:: aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee\n  - child [[Unchanged]]\n- last";

    fn rows(index: &Index, sql: &str) -> Vec<Vec<Value>> {
        let mut stmt = index.conn.prepare(sql).expect("prepare diff");
        let cols = stmt.column_count();
        stmt.query_map([], |row| (0..cols).map(|i| row.get(i)).collect())
            .expect("query diff")
            .collect::<Result<_, _>>()
            .expect("read diff")
    }

    fn equivalent(incremental: &Index, full: &Index) {
        for sql in [
            "SELECT * FROM file_baseline",
            "SELECT name, name_key, kind, journal_date, block_count, revision FROM pages",
            "SELECT child.preorder, parent.preorder, child.depth, child.sibling_index,
                    child.marker_kind, child.heading_level, child.text, child.durable_id,
                    child.ephemeral_id IS NOT NULL, child.task_marker, child.priority
               FROM blocks child LEFT JOIN blocks parent ON parent.id = child.parent_id
              ORDER BY child.preorder",
            "SELECT ordinal, key, normalized_key, value, kind, scalar_integer
               FROM page_properties ORDER BY 1",
            "SELECT ordinal, member_ordinal, target_name, target_key, journal_date
               FROM page_property_refs ORDER BY 1, 2, 3",
            "SELECT name, name_key, kind FROM page_claims ORDER BY 1, 2, 3",
            "SELECT preorder, ordinal, key, normalized_key, value, kind, scalar_integer
               FROM block_properties JOIN blocks ON blocks.id = block_properties.block_id
              ORDER BY 1, 2",
            "SELECT preorder, ordinal, member_ordinal, target_name, target_key
               FROM block_property_refs JOIN blocks ON blocks.id = block_property_refs.block_id
              ORDER BY 1, 2, 3, 4",
            "SELECT preorder, kind, day, minute_of_day, repeater
               FROM block_timestamps JOIN blocks ON blocks.id = block_timestamps.block_id
              ORDER BY 1, 2",
            "SELECT preorder, ordinal, kind, target
               FROM block_embeds JOIN blocks ON blocks.id = block_embeds.block_id ORDER BY 1, 2",
            "SELECT preorder, ordinal, target
               FROM block_assets JOIN blocks ON blocks.id = block_assets.block_id ORDER BY 1, 2",
            "SELECT preorder, target_name, target_key
               FROM page_refs JOIN blocks ON blocks.id = page_refs.block_id ORDER BY 1, 2, 3",
            "SELECT preorder, target_uuid FROM block_refs JOIN blocks ON blocks.id = block_refs.block_id
              ORDER BY 1, 2",
            "SELECT preorder, name, name_key FROM tags JOIN blocks ON blocks.id = tags.block_id
              ORDER BY 1, 2, 3",
            "SELECT preorder, block_search.text FROM block_search JOIN blocks ON blocks.id = block_search.rowid
              WHERE block_search MATCH 'original OR edited OR child OR inserted OR last' ORDER BY 1",
            "SELECT preorder, block_search_cjk.text
               FROM block_search_cjk JOIN blocks ON blocks.id = block_search_cjk.rowid
              WHERE block_search_cjk MATCH 'u中 OR u日' ORDER BY 1",
        ] {
            assert_eq!(rows(incremental, sql), rows(full, sql), "{sql}");
        }
        assert!(rows(incremental, "PRAGMA foreign_key_check").is_empty());
    }

    fn baseline_for(source: &str) -> FileBaseline {
        FileBaseline::new(
            FileMetadata::from_stored(source.len() as u64, None),
            content_fingerprint(source),
        )
    }

    fn check_edit(index: &mut Index, full: &mut Index, source: &str, expected_delta: bool) {
        let doc = PageDocument::parse(source);
        let rules = PropertyRules::default();
        let page = super::super::ProjectedPage::project(&doc, &rules).expect("project");
        let baseline = baseline_for(source);
        let path = Path::new("pages/Test.md");
        let tx = index.conn.transaction().expect("transaction");
        let revision = super::super::advance_revision(&tx)
            .expect("advance")
            .revision();
        let input = PageWrite {
            path,
            fallback: "Test",
            date: None,
            page: &page,
            baseline,
            revision,
            lineage: None,
        };
        let delta = write(&tx, &input).expect("delta");
        assert_eq!(delta, expected_delta, "{source}");
        if !delta {
            super::super::write_prepared_page(&tx, &input).expect("fallback");
        }
        tx.commit().expect("commit");
        let projected =
            super::super::ProjectedPage::project_with_journal_titles(&doc, &rules, |_| None)
                .expect("project");
        full.replace_prepared_page(path, "Test", None, &projected, baseline)
            .expect("full projection");
        equivalent(index, full);
    }

    #[test]
    fn full_projection_and_block_delta_agree_with_facts_and_fallbacks() {
        let mut index = Index::open_in_memory().expect("delta index");
        let mut full = Index::open_in_memory().expect("full index");
        let source = format!("alias:: Alias\n\n{OLD}\n");
        check_edit(&mut index, &mut full, &source, false);
        let ids = |index: &Index| {
            rows(
                index,
                "SELECT ephemeral_id FROM blocks WHERE ephemeral_id IS NOT NULL ORDER BY preorder",
            )
        };
        let old_ids = ids(&index);
        check_edit(&mut index, &mut full, &source, true);
        assert_eq!(ids(&index), old_ids);
        let source = format!("alias:: Other alias\n\n{NEW}\n");
        check_edit(&mut index, &mut full, &source, true);
        // The edited block states an `id::` on both sides; the child and `last` did not change.
        assert_eq!(ids(&index), old_ids);
        let prepended = format!("alias:: Other alias\n\n- inserted\n{NEW}\n");
        check_edit(&mut index, &mut full, &prepended, true);
        check_edit(&mut index, &mut full, &source, false);
        let moved = source.replace("  - child", "- child");
        check_edit(&mut index, &mut full, &moved, false);
        let renamed = format!("title:: New title\n{moved}");
        check_edit(&mut index, &mut full, &renamed, false);
        let continuation = "title:: New title\n\n-\nSCHEDULED: <2026-12-12 Sat>\n- last\n";
        check_edit(&mut index, &mut full, continuation, false);
        let stored_text = "SELECT text FROM blocks ORDER BY preorder";
        assert_eq!(rows(&index, "SELECT * FROM block_timestamps").len(), 1);
        let text = rows(&index, stored_text);
        let marker_line = continuation.replace("-\nSCHEDULED", "- SCHEDULED");
        check_edit(&mut index, &mut full, &marker_line, true);
        assert_eq!(rows(&index, stored_text), text);
        assert!(rows(&index, "SELECT * FROM block_timestamps").is_empty());
    }

    #[test]
    fn a_text_edit_keeps_the_ids_of_the_blocks_it_did_not_touch() {
        let mut index = Index::open_in_memory().expect("delta index");
        let mut full = Index::open_in_memory().expect("full index");
        let id_of = |index: &Index, preorder: u32| {
            rows(
                index,
                &format!("SELECT ephemeral_id FROM blocks WHERE preorder = {preorder}"),
            )
        };
        check_edit(&mut index, &mut full, "- one\n  - two\n- three\n", false);
        let before: Vec<_> = (0..3).map(|preorder| id_of(&index, preorder)).collect();

        check_edit(
            &mut index,
            &mut full,
            "- one\n  - two edited\n- three\n",
            true,
        );
        assert_eq!(id_of(&index, 0), before[0]);
        assert_ne!(id_of(&index, 1), before[1]);
        assert_eq!(id_of(&index, 2), before[2]);

        // A move hands an id to a row the delta did not align it with, so the full replacement
        // assigns it, and the moved block keeps its id there too.
        let three = id_of(&index, 2);
        check_edit(
            &mut index,
            &mut full,
            "- three\n- one\n  - two edited\n",
            false,
        );
        assert_eq!(id_of(&index, 0), three);
        assert_eq!(id_of(&index, 1), before[0]);
    }

    #[test]
    fn seeded_writes_match_full_projection() {
        let mut index = Index::open_in_memory().expect("delta index");
        let mut full = Index::open_in_memory().expect("full index");
        let mut blocks = vec!["- first [[One]] #tag\n".to_owned()];
        test_support::project(&mut index, "Test", &blocks.concat()).expect("initial page");
        test_support::project(&mut full, "Test", &blocks.concat()).expect("initial page");
        let mut seed = 23_u32;
        for n in 0..64 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let position = ((seed >> 8) as usize) % blocks.len();
            let block = format!("- inserted {n} 中文 [[Namespace/{seed}]] #tag\n  - child {n}\n");
            let delta = match (seed >> 28) % 4 {
                0 => {
                    blocks[position] = if blocks[position].contains("  - child") {
                        block
                    } else {
                        format!("- edited {n} 日本 [[Other]]\n")
                    };
                    true
                }
                1 => {
                    blocks.insert(position, block);
                    true
                }
                2 if blocks.len() > 1 => {
                    blocks.remove(position);
                    false
                }
                _ => {
                    blocks.push(block);
                    true
                }
            };
            check_edit(&mut index, &mut full, &blocks.concat(), delta);
        }
    }
}
