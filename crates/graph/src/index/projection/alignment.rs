//! Which old block row continues which new block, and which ids that decision carries.
//!
//! A page's Markdown is the authority and its rows are derived, so a re-projection has to decide
//! correspondence from two readings of one page. That decision is made here and only here: the
//! projection layer hands in the stored rows and the freshly parsed blocks and asks for the ids the
//! new blocks keep. Both publication paths call this one function, so a full replacement and an
//! incremental delta cannot answer different ids for the same edit.
//!
//! The rule is ordered passes over one bijection — a stated `id::`, then a uniquely reading subtree,
//! then the siblings of two paired parents — and it abstains rather than guesses wherever two old
//! rows could equally be the same block. ADR-0019 records why: an id that expires costs a re-read,
//! and an id that moves to a neighbouring block corrupts a write that no later check can catch.
//!
//! Everything below is a private detail of that rule except [`reuse_by_content`], the entry point,
//! and [`StoredIdentity`], the shape the projection layer fills in.

use std::collections::{HashMap, HashSet};

use crate::domain::EphemeralId;

use super::{marker_kind, ProjectedBlock};

/// One stored block row, as the alignment between an old page and a new one reads it.
pub(crate) struct StoredIdentity {
    /// Depth-first position among the page's blocks.
    pub(super) preorder: u32,
    /// Preorder position of the parent block, or `None` for a top-level block.
    pub(super) parent: Option<u32>,
    /// The `marker_kind` column: `bullet` or `heading`.
    pub(super) kind: String,
    /// The `heading_level` column: the `#` count of a heading, `None` for a bullet.
    pub(super) level: Option<u8>,
    /// The block's own text, without its children.
    pub(super) text: String,
    /// The `id::` UUID the block states, when it states one.
    pub(super) durable: Option<String>,
    /// The random id the block was projected with, when it states no `id::`.
    pub(super) ephemeral: Option<EphemeralId>,
}

/// What an alignment compares between one stored block and one fresh one.
///
/// The kind, the heading level and the text are the block's own. The level belongs to the key because
/// two same-text headings of different levels are distinguishable, and a key without it pairs them by
/// position once they swap; a level change alone is recovered by [`relevelled`], only where the text
/// leaves no other candidate. The last element is the evidence its children already carry: for each
/// child an earlier pass matched, the stored position that child was matched with, sorted. Two blocks
/// that read alike but whose matched children are different children are therefore not the same
/// block, which is what stops a parent from keeping its id while its children moved out and another
/// block's children moved in. The evidence is a set, not a sequence: children reordered under one
/// parent are still that parent's children. A child's text is not evidence: an unmoved child is
/// evidence only through the match that found it.
type OwnKey = (String, Option<u8>, String, Vec<u32>);

/// The ids a changed page's blocks keep from its old rows.
///
/// Identity is decided in ordered passes, and each pass pairs at most one old block with one new
/// block:
///
/// 1. A stated `id::` that occurs exactly once on each side is the same block on both sides, even
///    when its text changed. A UUID repeated on either side anchors nothing: the file does not say
///    which copy is which.
/// 2. A subtree that reads identically on both sides, all the way down, and occurs exactly once on
///    each side is the same subtree even when it moved, because nothing else on the page could be
///    it. This is what carries an id across a reordering.
/// 3. The children of two already-paired parents are aligned among themselves: a key that occurs
///    exactly once in both sibling lists is an anchor, the anchors that keep their relative order
///    form the frame, and a run between two anchors is paired positionally only when the old and
///    new runs read identically key for key.
/// 4. Everything else abstains. Those blocks mint new ids.
///
/// The refusal in the last rule is the point of the whole arrangement. Deciding identity by content
/// across the page instead re-binds a held id to a different block in four routine edits: deleting
/// one of two same-text blocks under different parents, editing the first of two identical siblings
/// (the edited block's old id lands on the untouched one), inserting an identical sibling above a
/// pair, and deleting one of two same-text parents that carry different children. Each of those hands
/// an id to a block the caller never meant — and to a block whose own text is unchanged, so no later
/// text check can notice. An id that expires costs a re-read; an id that aliases corrupts an edit.
///
/// Both publication paths call this, so a full replacement and an incremental delta answer the same
/// ids for the same edit.
pub(crate) fn reuse_by_content<'a>(
    stored: impl IntoIterator<Item = StoredIdentity>,
    blocks: &'a [ProjectedBlock],
) -> HashMap<u32, EphemeralId> {
    let mut rows: HashMap<u32, StoredIdentity> = HashMap::new();
    let mut stored_children: HashMap<Option<u32>, Vec<u32>> = HashMap::new();
    let mut order: Vec<u32> = Vec::new();
    for row in stored {
        order.push(row.preorder);
        stored_children
            .entry(row.parent)
            .or_default()
            .push(row.preorder);
        rows.insert(row.preorder, row);
    }
    order.sort_unstable();

    let mut fresh: HashMap<u32, &'a ProjectedBlock> = HashMap::new();
    let mut fresh_children: HashMap<Option<u32>, Vec<u32>> = HashMap::new();
    for block in blocks {
        fresh_children
            .entry(block.parent)
            .or_default()
            .push(block.preorder);
        fresh.insert(block.preorder, block);
    }

    let mut reusable: HashMap<u32, EphemeralId> = HashMap::new();
    let mut paired_stored: HashMap<u32, u32> = HashMap::new();
    let mut paired_fresh: HashMap<u32, u32> = HashMap::new();
    let mut pending: Vec<(Option<u32>, Option<u32>)> = Vec::new();
    for (stored_preorder, fresh_preorder) in durable_pairs(&rows, blocks) {
        if pair(
            &rows,
            &fresh,
            &mut reusable,
            &mut paired_stored,
            &mut paired_fresh,
            stored_preorder,
            fresh_preorder,
        ) {
            pending.push((Some(stored_preorder), Some(fresh_preorder)));
        }
    }
    for (stored_root, fresh_root) in subtree_pairs(&rows, &stored_children, &fresh, &fresh_children)
    {
        // A root an earlier walk already reached through its ancestor costs nothing to skip, and the
        // walks are ordered so an ancestor is always seen first.
        if paired_stored.contains_key(&stored_root) {
            continue;
        }
        for (stored_preorder, fresh_preorder) in
            subtree_walk(stored_root, fresh_root, &stored_children, &fresh_children)
        {
            // A pair already recorded is one an earlier pass trusted more: the page root is paired
            // first, and a stated `id::` outranks a subtree that merely reads the same.
            if pair(
                &rows,
                &fresh,
                &mut reusable,
                &mut paired_stored,
                &mut paired_fresh,
                stored_preorder,
                fresh_preorder,
            ) {
                pending.push((Some(stored_preorder), Some(fresh_preorder)));
            }
        }
    }

    // Only the children of a pair the passes above already trust are aligned, so a block whose
    // parent is ambiguous is never given an id on the strength of its own text alone.
    pending.push((None, None));
    while let Some((stored_parent, fresh_parent)) = pending.pop() {
        let stored_kids = sibling_keys(&rows, &stored_children, &paired_stored, stored_parent);
        let fresh_kids = fresh_sibling_keys(&fresh, &fresh_children, &paired_fresh, fresh_parent);
        let mut found = align_siblings(&stored_kids, &fresh_kids);
        let stored_readings = readings(
            stored_children
                .get(&stored_parent)
                .into_iter()
                .flatten()
                .filter_map(|preorder| rows.get(preorder))
                .map(|row| (row.kind.as_str(), row.text.as_str())),
        );
        let fresh_readings = readings(
            fresh_children
                .get(&fresh_parent)
                .into_iter()
                .flatten()
                .filter_map(|preorder| fresh.get(preorder))
                .map(|block| (marker_kind(block.marker).0, block.text.as_str())),
        );
        let relevelled = relevelled(
            &stored_kids,
            &fresh_kids,
            &found,
            &stored_readings,
            &fresh_readings,
        );
        found.extend(relevelled);
        // The runs are filled last, once every pair the passes above trust is known: a pair found
        // after the first alignment (a heading whose level changed) is a boundary too, and the
        // siblings it separates must still be able to keep their ids.
        let runs = fill_identical_runs(&stored_kids, &fresh_kids, &found);
        found.extend(runs);
        for (stored_preorder, fresh_preorder) in found {
            if pair(
                &rows,
                &fresh,
                &mut reusable,
                &mut paired_stored,
                &mut paired_fresh,
                stored_preorder,
                fresh_preorder,
            ) {
                pending.push((Some(stored_preorder), Some(fresh_preorder)));
            }
        }
    }
    reusable
}

/// The stored children of one parent that no pass has paired yet, with their keys, in document
/// order.
fn sibling_keys(
    rows: &HashMap<u32, StoredIdentity>,
    children: &HashMap<Option<u32>, Vec<u32>>,
    paired: &HashMap<u32, u32>,
    parent: Option<u32>,
) -> Vec<(u32, OwnKey)> {
    children
        .get(&parent)
        .into_iter()
        .flatten()
        .filter(|preorder| !paired.contains_key(preorder))
        .filter_map(|preorder| {
            let row = rows.get(preorder)?;
            Some((
                *preorder,
                (
                    row.kind.clone(),
                    row.level,
                    row.text.clone(),
                    stored_child_evidence(*preorder, children, paired),
                ),
            ))
        })
        .collect()
}

/// The fresh children of one parent that no pass has paired yet, with their keys, in document order.
fn fresh_sibling_keys(
    fresh: &HashMap<u32, &ProjectedBlock>,
    children: &HashMap<Option<u32>, Vec<u32>>,
    paired: &HashMap<u32, u32>,
    parent: Option<u32>,
) -> Vec<(u32, OwnKey)> {
    children
        .get(&parent)
        .into_iter()
        .flatten()
        .filter(|preorder| !paired.contains_key(preorder))
        .filter_map(|preorder| {
            let block = fresh.get(preorder)?;
            let (kind, level) = marker_kind(block.marker);
            Some((
                *preorder,
                (
                    kind.to_owned(),
                    level,
                    block.text.clone(),
                    fresh_child_evidence(*preorder, children, paired),
                ),
            ))
        })
        .collect()
}

/// Record one stored↔fresh pair and the ephemeral id it carries, unless either side is taken.
///
/// `paired_stored` and `paired_fresh` are one bijection seen from both ends, so a block is paired at
/// most once on each side: no id is carried to a second block and no block takes an id another pair
/// already claimed. A fresh block that states an `id::` has no ephemeral id to carry, so the pair is
/// still recorded — its children need a scope to be aligned in — without one.
fn pair(
    rows: &HashMap<u32, StoredIdentity>,
    fresh: &HashMap<u32, &ProjectedBlock>,
    reusable: &mut HashMap<u32, EphemeralId>,
    paired_stored: &mut HashMap<u32, u32>,
    paired_fresh: &mut HashMap<u32, u32>,
    stored_preorder: u32,
    fresh_preorder: u32,
) -> bool {
    let (Some(row), Some(block)) = (rows.get(&stored_preorder), fresh.get(&fresh_preorder)) else {
        return false;
    };
    if paired_stored.contains_key(&stored_preorder) || paired_fresh.contains_key(&fresh_preorder) {
        return false;
    }
    paired_stored.insert(stored_preorder, fresh_preorder);
    paired_fresh.insert(fresh_preorder, stored_preorder);
    if block.durable_id.is_none() {
        if let Some(id) = row.ephemeral.as_ref() {
            reusable.insert(fresh_preorder, id.clone());
        }
    }
    true
}

/// The `id::` pairs the two sides agree on, as `(stored preorder, fresh preorder)`.
///
/// A UUID that occurs exactly once in the stored page and exactly once in the fresh one is the same
/// block on both sides even when its text changed, which is what makes a stated `id::` the one
/// anchor an edited block keeps. A UUID repeated on either side anchors nothing: pairing a guess
/// would carry an id to a block that may be a different one.
fn durable_pairs(
    rows: &HashMap<u32, StoredIdentity>,
    blocks: &[ProjectedBlock],
) -> Vec<(u32, u32)> {
    let mut stored_counts: HashMap<&str, usize> = HashMap::new();
    for row in rows.values() {
        if let Some(id) = row.durable.as_deref() {
            *stored_counts.entry(id).or_default() += 1;
        }
    }
    let mut stored_by_id: HashMap<&str, u32> = HashMap::new();
    for (preorder, row) in rows {
        if let Some(id) = row.durable.as_deref() {
            if stored_counts[id] == 1 {
                stored_by_id.insert(id, *preorder);
            }
        }
    }
    let mut fresh_counts: HashMap<String, usize> = HashMap::new();
    for block in blocks {
        if let Some(id) = &block.durable_id {
            *fresh_counts.entry(id.to_string()).or_default() += 1;
        }
    }
    let mut pairs = Vec::new();
    for block in blocks {
        let Some(id) = &block.durable_id else {
            continue;
        };
        let id = id.to_string();
        if fresh_counts.get(&id) != Some(&1) {
            continue;
        }
        if let Some(preorder) = stored_by_id.get(id.as_str()) {
            pairs.push((*preorder, block.preorder));
        }
    }
    pairs
}

/// The root pairs whose whole subtree reads the same on both sides and occurs once per side.
///
/// A subtree is content-addressed without hashing: [`story_ids`] interns each block's own key
/// together with the interned numbers of its children, so two subtrees are one story exactly when
/// they read the same all the way down. Uniqueness is therefore exact rather than a 64-bit guess,
/// which is what it has to be: a collision here would be a silent alias.
fn subtree_pairs(
    rows: &HashMap<u32, StoredIdentity>,
    stored_children: &HashMap<Option<u32>, Vec<u32>>,
    fresh: &HashMap<u32, &ProjectedBlock>,
    fresh_children: &HashMap<Option<u32>, Vec<u32>>,
) -> Vec<(u32, u32)> {
    let mut interner: HashMap<Story, u32> = HashMap::new();
    let stored_story = story_ids(
        rows.keys().copied(),
        stored_children,
        |preorder| {
            rows.get(&preorder).map(|row| {
                (
                    row.kind.clone(),
                    row.level,
                    row.text.clone(),
                    row.durable.clone(),
                )
            })
        },
        &mut interner,
    );
    let fresh_story = story_ids(
        fresh.keys().copied(),
        fresh_children,
        |preorder| {
            fresh.get(&preorder).map(|block| {
                let (kind, level) = marker_kind(block.marker);
                (
                    kind.to_owned(),
                    level,
                    block.text.clone(),
                    block.durable_id.as_ref().map(ToString::to_string),
                )
            })
        },
        &mut interner,
    );

    // A page whose levels changed somewhere cannot be aligned by level alone, and a subtree anchor is
    // the strongest form of that: `# Notes` and `## Notes` demoted one level make the old `## Notes`
    // story equal to the fresh one at the *other* position. Where any level moved, only a block whose
    // text is unique on both sides may be anchored, because no other block could be it.
    let levels_changed = page_levels(rows.values().map(|row| row.level))
        != page_levels(fresh.values().map(|block| marker_kind(block.marker).1));
    let stored_texts = text_counts(rows.values().map(|row| row.text.as_str()));
    let fresh_texts = text_counts(fresh.values().map(|block| block.text.as_str()));

    let stored_counts = story_counts(&stored_story);
    let fresh_counts = story_counts(&fresh_story);
    let mut fresh_by_story: HashMap<u32, u32> = HashMap::new();
    for (preorder, story) in &fresh_story {
        if fresh_counts.get(story) == Some(&1) {
            fresh_by_story.insert(*story, *preorder);
        }
    }
    let mut order: Vec<u32> = stored_story.keys().copied().collect();
    order.sort_unstable();
    let mut pairs = Vec::new();
    for preorder in order {
        let Some(story) = stored_story.get(&preorder) else {
            continue;
        };
        if stored_counts.get(story) != Some(&1) || fresh_counts.get(story) != Some(&1) {
            continue;
        }
        if let Some(fresh_preorder) = fresh_by_story.get(story) {
            let row = rows.get(&preorder);
            let block = fresh.get(fresh_preorder);
            if levels_changed {
                let unique = row.is_some_and(|row| stored_texts.get(row.text.as_str()) == Some(&1))
                    && block.is_some_and(|block| fresh_texts.get(block.text.as_str()) == Some(&1));
                if !unique {
                    continue;
                }
            }
            pairs.push((preorder, *fresh_preorder));
        }
    }
    pairs
}

/// A block's own key (kind, heading level, text), the `id::` it states, and the stories of its
/// children.
///
/// The stated id is part of the story even though a block that states one carries no ephemeral id of
/// its own: without it, two subtrees that read the same but hold different `id::` values would be one
/// story, and the positional walk of a matched pair would pair a child with a block another pass had
/// already paired differently.
type Story = (String, Option<u8>, String, Option<String>, Vec<u32>);

/// Intern one story number per block, bottom-up, so equal numbers mean equal subtrees.
///
/// Preorder puts every parent before its children, so walking the positions in reverse visits a
/// block only after its whole subtree has a number. The interner is shared by the two sides, which
/// is what makes the numbers comparable across them.
fn story_ids(
    preorders: impl Iterator<Item = u32>,
    children: &HashMap<Option<u32>, Vec<u32>>,
    key_of: impl Fn(u32) -> Option<(String, Option<u8>, String, Option<String>)>,
    interner: &mut HashMap<Story, u32>,
) -> HashMap<u32, u32> {
    let mut order: Vec<u32> = preorders.collect();
    order.sort_unstable();
    let mut stories = HashMap::new();
    for preorder in order.into_iter().rev() {
        let Some((kind, level, text, durable)) = key_of(preorder) else {
            continue;
        };
        let kids: Vec<u32> = children
            .get(&Some(preorder))
            .into_iter()
            .flatten()
            .filter_map(|kid| stories.get(kid).copied())
            .collect();
        let next = u32::try_from(interner.len()).unwrap_or(u32::MAX);
        let story = *interner
            .entry((kind, level, text, durable, kids))
            .or_insert(next);
        stories.insert(preorder, story);
    }
    stories
}

/// The distinct levels a page states.
fn page_levels(levels: impl IntoIterator<Item = Option<u8>>) -> HashSet<Option<u8>> {
    levels.into_iter().collect()
}

/// How often each own text occurs on one side.
fn text_counts<'a>(texts: impl IntoIterator<Item = &'a str>) -> HashMap<&'a str, usize> {
    let mut counts = HashMap::new();
    for text in texts {
        *counts.entry(text).or_default() += 1;
    }
    counts
}

/// How often each story occurs on one side.
fn story_counts(stories: &HashMap<u32, u32>) -> HashMap<u32, usize> {
    let mut counts = HashMap::new();
    for story in stories.values() {
        *counts.entry(*story).or_default() += 1;
    }
    counts
}

/// Every `(stored, fresh)` pair inside two subtrees that already read the same all the way down.
fn subtree_walk(
    stored_root: u32,
    fresh_root: u32,
    stored_children: &HashMap<Option<u32>, Vec<u32>>,
    fresh_children: &HashMap<Option<u32>, Vec<u32>>,
) -> Vec<(u32, u32)> {
    let mut pairs = Vec::new();
    let mut pending = vec![(stored_root, fresh_root)];
    while let Some((stored, fresh)) = pending.pop() {
        pairs.push((stored, fresh));
        let stored_kids = stored_children
            .get(&Some(stored))
            .map_or(&[][..], Vec::as_slice);
        let fresh_kids = fresh_children
            .get(&Some(fresh))
            .map_or(&[][..], Vec::as_slice);
        for (stored_kid, fresh_kid) in stored_kids.iter().zip(fresh_kids) {
            pending.push((*stored_kid, *fresh_kid));
        }
    }
    pairs
}

/// The stored positions a block's already-matched children were matched with, in ascending order.
///
/// A stored child's own position is what its parent's fresh counterpart must also report, so the two
/// sides are comparable: an empty list means "no child of mine was matched by an earlier pass", and a
/// list that differs says the children under these two blocks are not the same children.
fn stored_child_evidence(
    preorder: u32,
    children: &HashMap<Option<u32>, Vec<u32>>,
    paired: &HashMap<u32, u32>,
) -> Vec<u32> {
    children
        .get(&Some(preorder))
        .into_iter()
        .flatten()
        .filter(|child| paired.contains_key(child))
        .copied()
        .collect()
}

/// The stored positions of a fresh block's already-matched children, in ascending order.
///
/// Sorted so it compares as a set with [`stored_child_evidence`]: children that only swapped places
/// under one parent are the same children, and must not cost that parent its id.
fn fresh_child_evidence(
    preorder: u32,
    children: &HashMap<Option<u32>, Vec<u32>>,
    paired: &HashMap<u32, u32>,
) -> Vec<u32> {
    let mut evidence: Vec<u32> = children
        .get(&Some(preorder))
        .into_iter()
        .flatten()
        .filter_map(|child| paired.get(child).copied())
        .collect();
    evidence.sort_unstable();
    evidence
}

/// Pair the children of one pair of parents, refusing to pair anything ambiguous.
///
/// Both sides arrive in document order and without the blocks an earlier pass already paired. The
/// result is 1-1 by construction: an anchor is unique on both sides, and the runs between anchors are
/// paired positionally only when they read identically, so no entry is taken twice.
fn align_siblings(stored: &[(u32, OwnKey)], fresh: &[(u32, OwnKey)]) -> Vec<(u32, u32)> {
    let mut stored_counts: HashMap<&OwnKey, usize> = HashMap::new();
    for (_, key) in stored {
        *stored_counts.entry(key).or_default() += 1;
    }
    let mut fresh_counts: HashMap<&OwnKey, usize> = HashMap::new();
    for (_, key) in fresh {
        *fresh_counts.entry(key).or_default() += 1;
    }
    let mut stored_unique: HashMap<&OwnKey, usize> = HashMap::new();
    for (index, (_, key)) in stored.iter().enumerate() {
        if stored_counts[key] == 1 {
            stored_unique.insert(key, index);
        }
    }

    // A key that reads the same exactly once on each side is an anchor: there is no other candidate
    // for it on either side, so pairing it cannot take an id that belongs to a different block.
    let mut anchors: Vec<(usize, usize)> = Vec::new();
    for (fresh_index, (_, key)) in fresh.iter().enumerate() {
        if fresh_counts[key] != 1 {
            continue;
        }
        if let Some(stored_index) = stored_unique.get(key) {
            anchors.push((*stored_index, fresh_index));
        }
    }
    anchors.sort_unstable();

    // An anchor whose own reading repeats among the siblings is unique only through its children's
    // evidence. That evidence says which children a block holds, not which of two same-text blocks
    // stayed put: when such an anchor crosses another, a child moved between twins and either twin
    // could be the one that moved, so it anchors nothing rather than letting the order pick one.
    let mut stored_own: HashMap<Reading<'_>, usize> = HashMap::new();
    for (_, key) in stored {
        *stored_own.entry(own_reading(key)).or_default() += 1;
    }
    let mut fresh_own: HashMap<Reading<'_>, usize> = HashMap::new();
    for (_, key) in fresh {
        *fresh_own.entry(own_reading(key)).or_default() += 1;
    }
    let by_evidence = |&(stored_index, _): &(usize, usize)| {
        let reading = own_reading(&stored[stored_index].1);
        stored_own[&reading] != 1 || fresh_own.get(&reading) != Some(&1)
    };
    let crosses = |a: &(usize, usize), b: &(usize, usize)| (a.0 < b.0) != (a.1 < b.1);
    let anchors: Vec<(usize, usize)> = anchors
        .iter()
        .filter(|anchor| {
            !by_evidence(anchor) || !anchors.iter().any(|other| crosses(anchor, other))
        })
        .copied()
        .collect();
    // A list whose levels changed cannot say which heading moved which way: demoting `# Notes` and
    // `## Notes` one level leaves a `## Notes` that could be either of them, and pairing by level
    // would hand the second one's id to the first. Where the levels differ at all, an anchor is kept
    // only when its neighbours read the same on both sides — the one arrangement that rules the
    // permutation out.
    let anchors: Vec<(usize, usize)> = if level_set(stored) == level_set(fresh) {
        anchors
    } else {
        anchors
            .into_iter()
            .filter(|&(stored_index, fresh_index)| {
                neighbours(stored, stored_index) == neighbours(fresh, fresh_index)
            })
            .collect()
    };
    longest_increasing(&anchors)
        .into_iter()
        .map(|(stored_index, fresh_index)| (stored[stored_index].0, fresh[fresh_index].0))
        .collect()
}

/// Pair the identical runs between the pairs already found, position by position.
///
/// A run is the stretch of siblings between two pairs that the passes above already trust. When the
/// old and new runs read identically, key for key, every block in it is where it was and keeps its
/// id — including a run of twins, which no unique key could anchor. A run that differs anywhere pairs
/// nothing: the difference is exactly what makes its members indistinguishable.
fn fill_identical_runs(
    stored: &[(u32, OwnKey)],
    fresh: &[(u32, OwnKey)],
    paired: &[(u32, u32)],
) -> Vec<(u32, u32)> {
    let stored_index: HashMap<u32, usize> = stored
        .iter()
        .enumerate()
        .map(|(index, (preorder, _))| (*preorder, index))
        .collect();
    let fresh_index: HashMap<u32, usize> = fresh
        .iter()
        .enumerate()
        .map(|(index, (preorder, _))| (*preorder, index))
        .collect();
    let mut boundaries: Vec<(usize, usize)> = paired
        .iter()
        .filter_map(|(stored, fresh)| Some((*stored_index.get(stored)?, *fresh_index.get(fresh)?)))
        .collect();
    boundaries.sort_unstable();
    boundaries.push((stored.len(), fresh.len()));

    let mut pairs = Vec::new();
    let mut start = (0usize, 0usize);
    for (stored_end, fresh_end) in boundaries {
        let run = stored_end.saturating_sub(start.0);
        let same_run = run == fresh_end.saturating_sub(start.1)
            && (0..run).all(|offset| stored[start.0 + offset].1 == fresh[start.1 + offset].1);
        if same_run {
            for offset in 0..run {
                pairs.push((stored[start.0 + offset].0, fresh[start.1 + offset].0));
            }
        }
        if stored_end < stored.len() {
            start = (stored_end + 1, fresh_end + 1);
        }
    }
    pairs
}

/// A key without its evidence: what the block itself reads.
/// The distinct levels a sibling list states, so a list whose levels changed as a whole is visible.
///
/// Distinct levels, not their counts: adding a block to a list adds an entry without changing which
/// levels the list states, and a guard that fired on every insert would expire ids it has no reason
/// to touch.
fn level_set(keys: &[(u32, OwnKey)]) -> HashSet<Option<u8>> {
    keys.iter().map(|(_, key)| key.1).collect()
}

/// One block's own reading: the marker that opened it, its heading level, and its own text.
type Reading<'a> = (&'a str, Option<u8>, &'a str);

/// What stands immediately before and after one entry, as the alignment reads a block.
fn neighbours(keys: &[(u32, OwnKey)], index: usize) -> (Option<Reading<'_>>, Option<Reading<'_>>) {
    let before = index.checked_sub(1).and_then(|index| keys.get(index));
    let after = keys.get(index + 1);
    (
        before.map(|(_, key)| own_reading(key)),
        after.map(|(_, key)| own_reading(key)),
    )
}

fn own_reading(key: &OwnKey) -> Reading<'_> {
    (key.0.as_str(), key.1, key.2.as_str())
}

/// How often each `(kind, text)` reading occurs among one parent's children, paired or not.
fn readings<'a>(
    children: impl Iterator<Item = (&'a str, &'a str)>,
) -> HashMap<(&'a str, &'a str), usize> {
    let mut counts = HashMap::new();
    for reading in children {
        *counts.entry(reading).or_default() += 1;
    }
    counts
}

/// The children whose heading level alone changed, paired after [`align_siblings`] left them.
///
/// The `#` count is formatting, so a heading that only changed level is still the block that was
/// read. A level-blind match is safe only where it cannot pick between distinguishable blocks: the
/// kind and text must occur exactly once among *all* children of the parent on each side, the
/// matched children's evidence must agree, and the level must differ — a same-level pair the
/// alignment refused (a crossing anchor) stays refused.
fn relevelled(
    stored: &[(u32, OwnKey)],
    fresh: &[(u32, OwnKey)],
    taken: &[(u32, u32)],
    stored_readings: &HashMap<(&str, &str), usize>,
    fresh_readings: &HashMap<(&str, &str), usize>,
) -> Vec<(u32, u32)> {
    let unique = |key: &OwnKey| {
        let reading = (key.0.as_str(), key.2.as_str());
        stored_readings.get(&reading) == Some(&1) && fresh_readings.get(&reading) == Some(&1)
    };
    let fresh_by_reading: HashMap<(&str, &str), &(u32, OwnKey)> = fresh
        .iter()
        .filter(|(preorder, key)| unique(key) && !taken.iter().any(|pair| pair.1 == *preorder))
        .map(|entry| ((entry.1 .0.as_str(), entry.1 .2.as_str()), entry))
        .collect();
    stored
        .iter()
        .filter(|(preorder, key)| unique(key) && !taken.iter().any(|pair| pair.0 == *preorder))
        .filter_map(|(preorder, key)| {
            let (fresh_preorder, fresh_key) =
                fresh_by_reading.get(&(key.0.as_str(), key.2.as_str()))?;
            (fresh_key.1 != key.1 && fresh_key.3 == key.3).then_some((*preorder, *fresh_preorder))
        })
        .collect()
}

/// One longest subsequence of `pairs` whose second element strictly increases.
///
/// The anchors are sorted by their stored position, so dropping the ones that do not also increase on
/// the fresh side keeps the paired blocks in the same relative order: a crossing pair would claim a
/// block moved past one that did not move at all.
fn longest_increasing(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut tails: Vec<usize> = Vec::new();
    let mut previous: Vec<Option<usize>> = vec![None; pairs.len()];
    for (index, (_, fresh)) in pairs.iter().enumerate() {
        let position = tails.partition_point(|&tail| pairs[tail].1 < *fresh);
        previous[index] = position.checked_sub(1).map(|before| tails[before]);
        match tails.get_mut(position) {
            Some(slot) => *slot = index,
            None => tails.push(index),
        }
    }
    let mut sequence = Vec::new();
    let mut cursor = tails.last().copied();
    while let Some(index) = cursor {
        sequence.push(pairs[index]);
        cursor = previous[index];
    }
    sequence.reverse();
    sequence
}
