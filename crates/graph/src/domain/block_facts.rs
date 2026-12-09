use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::{Timestamp, ZonedDateTime};

use super::{
    BlockView, OfMatrix, PageMetadata, PageProperty, PageVersion, QueryBlock, ReviewError,
    ReviewOutcome, ReviewState, SrsConfig, TaskTime,
};

/// A bounded query with its block facts and shared page context from the same index revision.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockFactsBatch<T = MatchFacts> {
    /// Matches in query order, including matches whose Markdown could not be joined to this revision.
    pub matches: Vec<MatchedBlock<T>>,
    /// Context of each successfully joined page, keyed by its stored spelling.
    pub pages: BTreeMap<String, FactPage>,
    /// Whether the query found more matches than its limit.
    pub truncated: bool,
}

/// One indexed match, with source facts only when its file agrees with the index.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchedBlock<T> {
    /// The indexed block, including marker, priority and independent scheduled/deadline stamps.
    pub block: QueryBlock,
    /// Source facts. Absent when the page was removed or its content has changed since projection.
    pub facts: Option<T>,
}

/// Context shared by every match from the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactPage {
    /// Page name, journal information, and the revision that projected this page.
    pub metadata: PageMetadata,
    /// The version of the indexed source bytes; suitable for a version-checked edit.
    pub version: PageVersion,
    /// Blocks in preorder. A match's preorder is its position in this vector.
    pub(crate) blocks: Arc<[ContextBlock]>,
}

impl FactPage {
    /// Blocks in preorder. A match's preorder is its position in this slice.
    pub fn blocks(&self) -> &[ContextBlock] {
        &self.blocks
    }

    /// Ancestors of the block in root-to-parent order.
    pub fn ancestors(&self, preorder: u32) -> Vec<&ContextBlock> {
        let mut ancestors = Vec::new();
        let mut parent = self
            .blocks
            .get(preorder as usize)
            .and_then(|block| block.block.parent_preorder());
        while let Some(block) = parent.and_then(|p| self.blocks.get(p as usize)) {
            ancestors.push(block);
            parent = block.block.parent_preorder();
        }
        ancestors.reverse();
        ancestors
    }

    /// Direct children of the block, in source order.
    pub fn children(&self, preorder: u32) -> impl Iterator<Item = &ContextBlock> {
        self.blocks
            .get(preorder as usize)
            .into_iter()
            .flat_map(|block| &block.children)
            .filter_map(|&child| self.blocks.get(child as usize))
    }
}

/// A block in the matched page's outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBlock {
    /// Indexed text, position and selector.
    pub block: BlockView,
    /// Zero-based child path accepted by the version-checked card write.
    pub child_path: Vec<u32>,
    /// Editable own text, without property lines.
    pub editable_text: String,
    /// Persisted Logseq fold state, not a client's local disclosure state.
    pub collapsed: bool,
    pub(crate) children: Vec<u32>,
}

/// The source facts of a query match, independent of presentation policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchFacts {
    /// Property lines in source order, duplicates included.
    pub properties: Vec<PageProperty>,
    /// Explicit page references in the block's text, including property lines.
    pub page_refs: Vec<String>,
    /// Explicit UUID block references in the block's text.
    pub block_refs: Vec<String>,
    /// Explicit tags in the block's text.
    pub tags: Vec<String>,
    /// Page links outside property lines.
    pub content_page_refs: Vec<String>,
    /// UUID block links outside property lines.
    pub content_block_refs: Vec<String>,
    /// Inline tags outside property lines.
    pub content_tags: Vec<String>,
    /// References from the effective `tags::` property, interpreted by the graph's rules.
    pub property_tags: Vec<String>,
    /// Open and closed LOGBOOK clocks, in source order.
    pub clocks: Vec<ClockFact>,
    /// Written DONE stamps from the LOGBOOK, in source order.
    pub completion_stamps: Vec<String>,
}

/// One structured LOGBOOK clock, using local civil time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockFact {
    /// Local start time.
    pub start: TaskTime,
    /// Local end time; absent for a running clock.
    pub end: Option<TaskTime>,
    /// Elapsed civil seconds; absent for running or backward intervals.
    pub duration_seconds: Option<u64>,
}

/// Additional facts for a direct flashcard match.
#[derive(Debug, Clone, PartialEq)]
pub struct CardMatchFacts {
    /// The block's own facts; use the shared page for the prompt and answer outline.
    pub block: MatchFacts,
    /// Logseq's review state, with the same defaults as a persisted review.
    pub state: ReviewState,
    /// Last valid written review time.
    pub last_reviewed: Option<Timestamp>,
    /// Last valid written review score.
    pub last_score: Option<u8>,
    /// Cloze answers and cues, in source order.
    pub clozes: Vec<ClozeFact>,
}

/// One written cloze in a flashcard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClozeFact {
    /// The text hidden by the cloze.
    pub answer: String,
    /// Optional written cue, including an explicitly empty cue.
    pub cue: Option<String>,
}

impl CardMatchFacts {
    /// Preview SM-5 with an explicit OF matrix, configuration and local time; writes nothing.
    pub fn preview(
        &self,
        score: u8,
        matrix: &OfMatrix,
        config: SrsConfig,
        now: &ZonedDateTime,
    ) -> Result<ReviewOutcome, ReviewError> {
        self.state
            .review_in_zone(score, matrix, config, now.timestamp(), now.time_zone())
    }
}
