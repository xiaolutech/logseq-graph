//! Explicit block continuity produced by an internal edit.
//!
//! External projection has only two page readings and must align them conservatively. An internal
//! edit also knows which block it moved, inserted, or removed. That knowledge is represented as a
//! partial bijection from old preorder positions to new ones and is carried beside the candidate
//! bytes, so projection never has to rediscover the operation from text.

use super::super::facts::PageFacts;
use super::super::line::LineSpan;
use super::super::parser::PageDocument;
use super::error::EditError;
use super::locator::{subtree_span, BlockLocator, MoveTarget};
use super::subtree::{pasted_start, place_of};

/// One edited page and the block continuity the edit can prove.
#[derive(Debug)]
pub(crate) struct EditOutcome {
    /// Candidate source bytes to write and observe.
    pub(crate) source: String,
    /// Old-to-new preorder continuity for the parsed blocks.
    pub(crate) lineage: BlockLineage,
}

/// A validated partial bijection from old block preorders to new block preorders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockLineage {
    old_to_new: Vec<Option<u32>>,
    new_len: usize,
}

impl BlockLineage {
    fn new(
        old_len: usize,
        new_len: usize,
        old_to_new: Vec<Option<u32>>,
    ) -> Result<Self, EditError> {
        let lineage = Self {
            old_to_new,
            new_len,
        };
        lineage.validate(old_len, new_len)?;
        Ok(lineage)
    }

    /// Identity over every block of one document.
    pub(crate) fn identity(document: &PageDocument) -> Self {
        let len = document.blocks_in_preorder().len();
        Self {
            old_to_new: (0..len).map(|index| Some(index as u32)).collect(),
            new_len: len,
        }
    }

    /// Compose this A-to-B mapping with a B-to-C mapping.
    pub(crate) fn compose(&self, next: &Self) -> Result<Self, EditError> {
        if self.new_len != next.old_to_new.len() {
            return Err(EditError::ContinuationChangesStructure);
        }
        let old_to_new = self
            .old_to_new
            .iter()
            .map(|old| old.and_then(|middle| next.old_to_new[middle as usize]))
            .collect();
        Self::new(self.old_to_new.len(), next.new_len, old_to_new)
    }

    /// Whether every block survives at its original preorder and no block was added.
    pub(crate) fn is_identity(&self) -> bool {
        self.new_len == self.old_to_new.len()
            && self
                .old_to_new
                .iter()
                .enumerate()
                .all(|(old, new)| *new == Some(old as u32))
    }

    /// The new preorder an old block continues at, if it survives.
    pub(crate) fn new_preorder(&self, old: u32) -> Option<u32> {
        self.old_to_new.get(old as usize).copied().flatten()
    }

    /// Check endpoint bounds and injectivity against the pages being projected.
    pub(crate) fn validate(&self, old_len: usize, new_len: usize) -> Result<(), EditError> {
        if self.old_to_new.len() != old_len || self.new_len != new_len {
            return Err(EditError::ContinuationChangesStructure);
        }
        let mut seen = vec![false; new_len];
        for new in self.old_to_new.iter().flatten() {
            let Some(slot) = seen.get_mut(*new as usize) else {
                return Err(EditError::ContinuationChangesStructure);
            };
            if *slot {
                return Err(EditError::ContinuationChangesStructure);
            }
            *slot = true;
        }
        Ok(())
    }

    fn unchanged(before: &PageDocument, after: &PageDocument) -> Result<Self, EditError> {
        let len = before.blocks_in_preorder().len();
        Self::new(
            len,
            after.blocks_in_preorder().len(),
            (0..len).map(|index| Some(index as u32)).collect(),
        )
    }

    fn inserted(before: &PageDocument, after: &PageDocument, at: usize) -> Result<Self, EditError> {
        let old_len = before.blocks_in_preorder().len();
        let new_len = after.blocks_in_preorder().len();
        if at > old_len || new_len != old_len.saturating_add(1) {
            return Err(EditError::ContinuationChangesStructure);
        }
        let old_to_new = (0..old_len)
            .map(|old| Some((old + usize::from(old >= at)) as u32))
            .collect();
        Self::new(old_len, new_len, old_to_new)
    }

    fn inserted_many(
        before: &PageDocument,
        after: &PageDocument,
        mut inserted: Vec<usize>,
    ) -> Result<Self, EditError> {
        inserted.sort_unstable();
        if inserted.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(EditError::ContinuationChangesStructure);
        }
        let old_len = before.blocks_in_preorder().len();
        let new_len = after.blocks_in_preorder().len();
        if new_len.checked_sub(old_len) != Some(inserted.len()) {
            return Err(EditError::ContinuationChangesStructure);
        }
        let mut inserted = inserted.into_iter().peekable();
        let mut old = 0;
        let mut old_to_new = vec![None; old_len];
        for new in 0..new_len {
            if inserted.peek() == Some(&new) {
                inserted.next();
            } else {
                let Some(slot) = old_to_new.get_mut(old) else {
                    return Err(EditError::ContinuationChangesStructure);
                };
                *slot = Some(new as u32);
                old += 1;
            }
        }
        Self::new(old_len, new_len, old_to_new)
    }

    fn removed(
        before: &PageDocument,
        after: &PageDocument,
        start: usize,
        count: usize,
    ) -> Result<Self, EditError> {
        let old_len = before.blocks_in_preorder().len();
        let new_len = after.blocks_in_preorder().len();
        let end = start
            .checked_add(count)
            .filter(|end| *end <= old_len)
            .ok_or(EditError::ContinuationChangesStructure)?;
        if old_len.checked_sub(count) != Some(new_len) {
            return Err(EditError::ContinuationChangesStructure);
        }
        let old_to_new = (0..old_len)
            .map(|old| {
                if old < start {
                    Some(old as u32)
                } else if old >= end {
                    Some((old - count) as u32)
                } else {
                    None
                }
            })
            .collect();
        Self::new(old_len, new_len, old_to_new)
    }

    fn moved(
        before: &PageDocument,
        after: &PageDocument,
        old_start: usize,
        new_start: usize,
        count: usize,
    ) -> Result<Self, EditError> {
        let old_len = before.blocks_in_preorder().len();
        let new_len = after.blocks_in_preorder().len();
        let old_end = old_start
            .checked_add(count)
            .filter(|end| *end <= old_len)
            .ok_or(EditError::ContinuationChangesStructure)?;
        new_start
            .checked_add(count)
            .filter(|end| *end <= old_len)
            .ok_or(EditError::ContinuationChangesStructure)?;
        if new_len != old_len {
            return Err(EditError::ContinuationChangesStructure);
        }
        let mut order: Vec<usize> = (0..old_len).collect();
        let moved: Vec<usize> = order.drain(old_start..old_end).collect();
        order.splice(new_start..new_start, moved);
        let mut old_to_new = vec![None; old_len];
        for (new, old) in order.into_iter().enumerate() {
            old_to_new[old] = Some(new as u32);
        }
        Self::new(old_len, new_len, old_to_new)
    }
}

impl EditOutcome {
    /// An edit whose operation preserves every block's place in the tree.
    pub(crate) fn unchanged(before: &PageDocument, source: String) -> Result<Self, EditError> {
        let after = PageDocument::parse(&source);
        let lineage = BlockLineage::unchanged(before, &after)?;
        Ok(Self { source, lineage })
    }

    /// An edit that appends one block after every existing block.
    pub(crate) fn appended(before: &PageDocument, source: String) -> Result<Self, EditError> {
        let at = before.blocks_in_preorder().len();
        Self::inserted_preorder(before, source, at)
    }

    /// An edit that inserts one block at the path its document edit answered.
    pub(crate) fn inserted(
        before: &PageDocument,
        source: String,
        path: &[u32],
    ) -> Result<Self, EditError> {
        let after = PageDocument::parse(&source);
        let at = preorder_of_path(&after, path)?;
        let lineage = BlockLineage::inserted(before, &after, at)?;
        Ok(Self { source, lineage })
    }

    /// An edit that inserts a run of new blocks at the paths its document edit answered.
    pub(crate) fn inserted_many(
        before: &PageDocument,
        source: String,
        paths: &[Vec<u32>],
    ) -> Result<Self, EditError> {
        let after = PageDocument::parse(&source);
        let inserted = paths
            .iter()
            .map(|path| preorder_of_path(&after, path))
            .collect::<Result<Vec<_>, _>>()?;
        let lineage = BlockLineage::inserted_many(before, &after, inserted)?;
        Ok(Self { source, lineage })
    }

    fn inserted_preorder(
        before: &PageDocument,
        source: String,
        at: usize,
    ) -> Result<Self, EditError> {
        let after = PageDocument::parse(&source);
        let lineage = BlockLineage::inserted(before, &after, at)?;
        Ok(Self { source, lineage })
    }

    fn removed(
        before: &PageDocument,
        source: String,
        start: usize,
        count: usize,
    ) -> Result<Self, EditError> {
        let after = PageDocument::parse(&source);
        let lineage = BlockLineage::removed(before, &after, start, count)?;
        Ok(Self { source, lineage })
    }

    fn moved(
        before: &PageDocument,
        source: String,
        old_start: usize,
        new_line: usize,
        count: usize,
    ) -> Result<Self, EditError> {
        let after = PageDocument::parse(&source);
        let new_start = preorder_at_line(&after, new_line)?;
        let lineage = BlockLineage::moved(before, &after, old_start, new_start, count)?;
        Ok(Self { source, lineage })
    }
}

impl PageDocument {
    pub(crate) fn split_block_with_lineage(
        &self,
        locator: BlockLocator<'_>,
        offset: usize,
    ) -> Result<EditOutcome, EditError> {
        let (start, count) = locate_subtree(self, &locator)?;
        let source = self.split_block_text(locator, offset)?;
        EditOutcome::inserted_preorder(self, source, start + count)
    }

    pub(crate) fn merge_block_with_lineage(
        &self,
        locator: BlockLocator<'_>,
    ) -> Result<EditOutcome, EditError> {
        let start = preorder_of_locator(self, &locator)?;
        let source = self.merge_block_text(locator)?;
        EditOutcome::removed(self, source, start, 1)
    }

    pub(crate) fn unwrap_block_with_lineage(
        &self,
        locator: BlockLocator<'_>,
    ) -> Result<EditOutcome, EditError> {
        let start = preorder_of_locator(self, &locator)?;
        let source = self.unwrap_block_text(locator)?;
        EditOutcome::removed(self, source, start, 1)
    }

    pub(crate) fn indent_block_with_lineage(
        &self,
        locator: BlockLocator<'_>,
    ) -> Result<EditOutcome, EditError> {
        let facts = PageFacts::extract(self);
        let own = Self::block_span(&facts, self, &locator)?;
        let place = place_of(self, own);
        let previous = place.previous.ok_or(EditError::NoPreviousSibling)?;
        let insert = subtree_span(self, previous).end();
        let (start, count) = locate_subtree(self, &locator)?;
        let new_line = pasted_start(subtree_span(self, own), insert);
        let source = self.indent_block_text(locator)?;
        EditOutcome::moved(self, source, start, new_line, count)
    }

    pub(crate) fn outdent_block_with_lineage(
        &self,
        locator: BlockLocator<'_>,
    ) -> Result<EditOutcome, EditError> {
        let facts = PageFacts::extract(self);
        let own = Self::block_span(&facts, self, &locator)?;
        let parent = place_of(self, own)
            .parent
            .ok_or(EditError::TopLevelCannotOutdent)?;
        let insert = subtree_span(self, parent).end();
        let (start, count) = locate_subtree(self, &locator)?;
        let new_line = pasted_start(subtree_span(self, own), insert);
        let source = self.outdent_block_text(locator)?;
        EditOutcome::moved(self, source, start, new_line, count)
    }

    pub(crate) fn move_block_with_lineage(
        &self,
        block: BlockLocator<'_>,
        target: MoveTarget<'_>,
    ) -> Result<EditOutcome, EditError> {
        let facts = PageFacts::extract(self);
        let own = Self::block_span(&facts, self, &block)?;
        let anchor =
            Self::block_span(&facts, self, target.anchor()).map_err(|error| match error {
                EditError::BlockNotFound => EditError::MoveTargetNotFound,
                other => other,
            })?;
        let (insert, _) = Self::paste_point(self, anchor, target.clone());
        let (start, count) = locate_subtree(self, &block)?;
        let new_line = pasted_start(subtree_span(self, own), insert);
        let source = self.move_block_text(block, target)?;
        EditOutcome::moved(self, source, start, new_line, count)
    }

    pub(crate) fn remove_block_with_lineage(
        &self,
        locator: BlockLocator<'_>,
    ) -> Result<EditOutcome, EditError> {
        let (start, count) = locate_subtree(self, &locator)?;
        let source = self.remove_block_text(locator)?;
        EditOutcome::removed(self, source, start, count)
    }

    pub(crate) fn remove_block_range_with_lineage(
        &self,
        first: BlockLocator<'_>,
        last: BlockLocator<'_>,
    ) -> Result<EditOutcome, EditError> {
        let (start, _) = locate_subtree(self, &first)?;
        let (last_start, last_count) = locate_subtree(self, &last)?;
        let source = self.remove_block_range_text(first, last)?;
        EditOutcome::removed(self, source, start, last_start + last_count - start)
    }
}

fn preorder_of_locator(
    document: &PageDocument,
    locator: &BlockLocator<'_>,
) -> Result<usize, EditError> {
    let facts = PageFacts::extract(document);
    let own = PageDocument::block_span(&facts, document, locator)?;
    preorder_of_span(document, own)
}

fn preorder_of_path(document: &PageDocument, path: &[u32]) -> Result<usize, EditError> {
    preorder_of_locator(document, &BlockLocator::Path(path))
}

fn preorder_of_span(document: &PageDocument, own: LineSpan) -> Result<usize, EditError> {
    document
        .blocks_in_preorder()
        .iter()
        .position(|block| block.own_span() == own)
        .ok_or(EditError::ContinuationChangesStructure)
}

fn preorder_at_line(document: &PageDocument, line: usize) -> Result<usize, EditError> {
    document
        .blocks_in_preorder()
        .iter()
        .position(|block| block.own_span().start() == line)
        .ok_or(EditError::ContinuationChangesStructure)
}

/// Return a subtree root's preorder and the number of blocks in that subtree.
fn locate_subtree(
    document: &PageDocument,
    locator: &BlockLocator<'_>,
) -> Result<(usize, usize), EditError> {
    let facts = PageFacts::extract(document);
    let own = PageDocument::block_span(&facts, document, locator)?;
    let subtree = subtree_span(document, own);
    let blocks = document.blocks_in_preorder();
    let start = blocks
        .iter()
        .position(|block| block.own_span() == own)
        .ok_or(EditError::ContinuationChangesStructure)?;
    let count = blocks
        .iter()
        .filter(|block| subtree.contains(block.own_span().start()))
        .count();
    Ok((start, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mappings_compose_through_inserts_moves_and_removals() {
        let original = PageDocument::parse("- a\n- b\n- c\n- d\n");
        let inserted = PageDocument::parse("- a\n- b\n- new\n- c\n- d\n");
        let insertion = BlockLineage::inserted(&original, &inserted, 2).expect("insert lineage");
        let moved = PageDocument::parse("- new\n- c\n- a\n- b\n- d\n");
        let movement = BlockLineage::moved(&inserted, &moved, 0, 2, 2).expect("move lineage");
        let removed = PageDocument::parse("- new\n- a\n- b\n- d\n");
        let removal = BlockLineage::removed(&moved, &removed, 1, 1).expect("remove lineage");
        let composed = insertion
            .compose(&movement)
            .expect("compose insertion and move")
            .compose(&removal)
            .expect("compose removal");

        assert_eq!(composed.old_to_new, vec![Some(1), Some(2), None, Some(3)]);
    }

    #[test]
    fn a_mapping_cannot_hand_two_old_blocks_to_one_new_block() {
        let error = BlockLineage::new(2, 2, vec![Some(0), Some(0)]);
        assert!(matches!(
            error,
            Err(EditError::ContinuationChangesStructure)
        ));
    }

    #[test]
    fn an_inserted_run_keeps_survivors_in_their_original_order() {
        let before = PageDocument::parse("- a\n- b\n");
        let after = PageDocument::parse("- new 1\n- a\n- new 2\n- b\n");
        let lineage = BlockLineage::inserted_many(&before, &after, vec![2, 0])
            .expect("two inserted positions");
        assert_eq!(lineage.old_to_new, vec![Some(1), Some(3)]);
    }
}
