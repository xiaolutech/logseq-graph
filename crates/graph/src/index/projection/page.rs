//! The rows one parsed page projects into.
//!
//! A [`PageDocument`] parse and the graph's property rules produce every row this module defines:
//! the blocks in preorder with their own text and facts, the links and tags they state, the
//! properties a page or block carries. Nothing here touches files or SQLite — the write side lives in
//! [`super::write`] — which is what keeps the projection a pure function of one parse.

use super::{IndexError, MAX_BLOCK_DEPTH};
use crate::document::{
    Block, BlockFacts, PageDocument, PageFacts, Property, PropertyFacts, PropertyRules,
    PropertyValue,
};
use crate::domain::{page_name_key, BlockId, BlockMarker, JournalDate, Priority, TaskMarker};
/// One block of a projected page, in preorder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectedBlock {
    /// Depth-first position among the page's blocks, starting at zero.
    ///
    /// This is also the position of the block in [`ProjectedPage::blocks`], so a parent's position
    /// is always smaller than its children's.
    pub(crate) preorder: u32,
    /// Preorder position of the parent block.
    pub(crate) parent: Option<u32>,
    /// Nesting depth, starting at zero for top-level blocks.
    pub(crate) depth: u32,
    /// Position among blocks that share the same parent.
    pub(crate) sibling_index: u32,
    /// Marker that opened the block.
    pub(crate) marker: BlockMarker,
    /// The block's own content, as [`BlockFacts::text`] reconstructs it from the same parse.
    pub(crate) text: String,
    /// The `id::` UUID the block states, or `None` when it states none.
    pub(crate) durable_id: Option<BlockId>,
    /// The task marker the block's text leads with, or `None` when the block is not a task.
    pub(crate) task_marker: Option<TaskMarker>,
    /// The priority that sits where a priority belongs, or `None`.
    pub(crate) priority: Option<Priority>,
}

/// The link facts of one block, identified the way a later reader will compare them.
///
/// `document::facts` de-duplicates a link with an ASCII-only comparison because it keeps text, not
/// identity. [`page_name_key`] is the authority on identity, so a block that writes `[[Ä]] [[ä]]`
/// produces one row here, and the first spelling is the one kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectedLinks {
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
    pub(crate) fn page_refs(&self) -> &[(String, String)] {
        &self.page_refs
    }

    /// Tags as `(name as written, page key)`, one per tag, in source order.
    pub(crate) fn tags(&self) -> &[(String, String)] {
        &self.tags
    }
}

/// Pair each name with its key, dropping a later spelling of a name already present.
pub(crate) fn keyed<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<(String, String)> {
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

/// One projected page-property reference: target name, folded key, and optional journal date.
pub(crate) type ProjectedPropertyRef = (String, String, Option<JournalDate>);

/// A page ready to be written as one unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectedPage {
    blocks: Vec<ProjectedBlock>,
    facts: PageFacts,
    links: Vec<ProjectedLinks>,
    page_properties: Vec<PropertyFacts>,
    page_property_refs: Vec<Vec<ProjectedPropertyRef>>,
    pub(crate) block_properties: Vec<Vec<PropertyFacts>>,
    title: Option<String>,
}

impl ProjectedPage {
    /// Project every block of `document` into preorder rows, and extract the page's content facts.
    ///
    /// Fails with [`IndexError::TooDeep`] when the page nests deeper than the index supports.
    #[cfg(test)]
    pub(crate) fn project(
        document: &PageDocument,
        rules: &PropertyRules,
    ) -> Result<Self, IndexError> {
        Self::project_with_journal_titles(document, rules, |_| None)
    }

    pub(crate) fn project_with_journal_titles(
        document: &PageDocument,
        rules: &PropertyRules,
        mut resolve_journal_title: impl FnMut(&str) -> Option<JournalDate>,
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
        let page_property_refs = page_properties
            .iter()
            .map(|facts| match &facts.value {
                PropertyValue::Refs(targets) => keyed(targets.iter().map(String::as_str))
                    .into_iter()
                    .map(|(name, key)| {
                        let date = resolve_journal_title(&name);
                        (name, key, date)
                    })
                    .collect(),
                _ => Vec::new(),
            })
            .collect();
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
            page_property_refs,
            block_properties,
            title,
        })
    }

    /// Blocks in preorder.
    pub(crate) fn blocks(&self) -> &[ProjectedBlock] {
        &self.blocks
    }

    /// Number of blocks in the page, at every depth.
    pub(crate) fn block_count(&self) -> u32 {
        self.blocks.len() as u32
    }

    /// Page properties from the page preamble, in source order.
    pub(crate) fn properties(
        &self,
    ) -> impl DoubleEndedIterator<Item = (&Property, &PropertyFacts)> {
        self.facts.properties().iter().zip(&self.page_properties)
    }

    pub(crate) fn page_property_rows(
        &self,
    ) -> impl Iterator<Item = (&Property, &PropertyFacts, &[ProjectedPropertyRef])> {
        self.facts
            .properties()
            .iter()
            .zip(&self.page_properties)
            .zip(&self.page_property_refs)
            .map(|((property, facts), refs)| (property, facts, refs.as_slice()))
    }

    pub(crate) fn name<'a>(&'a self, fallback: &'a str) -> &'a str {
        self.title.as_deref().unwrap_or(fallback)
    }

    /// Facts of the block at `preorder`.
    ///
    /// `preorder` must name a block of this page, which is what [`ProjectedBlock::preorder`] holds
    /// for every block the write path visits.
    pub(crate) fn block_facts(&self, preorder: u32) -> &BlockFacts {
        &self.facts.blocks()[preorder as usize]
    }

    /// Keyed page refs and tags of the block at `preorder`, which must name a block of this page.
    pub(crate) fn block_links(&self, preorder: u32) -> &ProjectedLinks {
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
