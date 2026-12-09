use std::collections::BTreeMap;

use crate::document::{BlockFacts, PageDocument, PageFacts, PropertyRules};
use crate::domain::{
    BlockFactsBatch, CardMatchFacts, ClockFact, ClozeFact, ContextBlock, FactPage, FlashcardQuery,
    MatchFacts, MatchedBlock, PropertyValue, QueryContext, QueryError, QueryExpr, QueryOutcome,
    Read,
};
use crate::engine::snapshot::{collapsed, page_version, properties, version_of_fingerprint};
use crate::engine::{EngineError, Graph, Reads};
use crate::index::{Index, IndexError};
use crate::source::{GraphSource, SourceError};

use super::search::execute_query;

impl Graph {
    /// Run a bounded block query and join its matches to their source facts and page outlines.
    ///
    /// The query, page rows and source fingerprints come from one index snapshot. A file is
    /// read and parsed at most once, and only joined if its bytes match that snapshot's
    /// fingerprint. A missing or changed file leaves its indexed matches in the answer with
    /// no source facts. A content-only change therefore never joins new facts to an old selector.
    pub fn query_block_facts(
        &mut self,
        expr: &QueryExpr,
        context: &QueryContext,
    ) -> Result<Read<BlockFactsBatch>, EngineError> {
        self.reads(self.freshness).query_block_facts(expr, context)
    }

    /// Project a bounded flashcard query into source and review facts under the same revision
    /// contract as [`Graph::query_block_facts`]. Does not read or change the live OF matrix.
    pub fn flashcard_facts(
        &mut self,
        query: &FlashcardQuery,
        context: &QueryContext,
    ) -> Result<Read<BlockFactsBatch<CardMatchFacts>>, EngineError> {
        self.reads(self.freshness).flashcard_facts(query, context)
    }
}

impl Reads<'_> {
    /// Like [`Graph::query_block_facts`], using this read's freshness policy.
    pub fn query_block_facts(
        &mut self,
        expr: &QueryExpr,
        context: &QueryContext,
    ) -> Result<Read<BlockFactsBatch>, EngineError> {
        if expr.is_page_level() {
            return Err(QueryError::Unsupported {
                form: "page-level query for block facts".to_owned(),
            }
            .into());
        }
        self.project_facts(expr, context, |facts, rules| {
            Some(match_facts(facts, rules))
        })
    }

    /// Like [`Graph::flashcard_facts`], using this read's freshness policy.
    pub fn flashcard_facts(
        &mut self,
        query: &FlashcardQuery,
        context: &QueryContext,
    ) -> Result<Read<BlockFactsBatch<CardMatchFacts>>, EngineError> {
        self.project_facts(query.expression(), context, |facts, rules| {
            let card = facts.flashcard(rules)?;
            Some(CardMatchFacts {
                block: match_facts(facts, rules),
                state: card.review_state(),
                last_reviewed: card.last_reviewed(),
                last_score: card.last_score(),
                clozes: card
                    .clozes()
                    .into_iter()
                    .map(|cloze| ClozeFact {
                        answer: cloze.answer().to_owned(),
                        cue: cloze.cue().map(str::to_owned),
                    })
                    .collect(),
            })
        })
    }

    fn project_facts<T>(
        &mut self,
        expr: &QueryExpr,
        context: &QueryContext,
        project: impl Fn(&BlockFacts, &PropertyRules) -> Option<T>,
    ) -> Result<Read<BlockFactsBatch<T>>, EngineError> {
        self.graph.read_answer(self.freshness, |index, source| {
            let answer = execute_query(index, source, expr, context)?;
            let QueryOutcome::Blocks(blocks) = answer.outcome else {
                return Err(QueryError::Unsupported {
                    form: "page-level query for block facts".to_owned(),
                }
                .into());
            };
            let mut by_page = BTreeMap::<_, Vec<_>>::new();
            for (position, block) in blocks.iter().enumerate() {
                by_page.entry(block.page()).or_default().push(position);
            }
            let mut facts: Vec<Option<T>> = (0..blocks.len()).map(|_| None).collect();
            let mut pages = BTreeMap::new();
            let rules_match = index.configuration_matches(source.signature())?;
            for (name, positions) in by_page.into_iter().filter(|_| rules_match) {
                if let Some((page, parsed)) = read_fact_page(index, source, name)? {
                    for position in positions {
                        let preorder = blocks[position].preorder() as usize;
                        let block = parsed
                            .blocks()
                            .get(preorder)
                            .ok_or_else(|| bad_page(name))?;
                        facts[position] = project(block, source.property_rules());
                    }
                    pages.insert(name.to_owned(), page);
                }
            }
            let matches = blocks
                .into_iter()
                .zip(facts)
                .map(|(block, facts)| MatchedBlock { block, facts })
                .collect();
            Ok(BlockFactsBatch {
                matches,
                pages,
                truncated: answer.truncated,
            })
        })
    }
}

fn read_fact_page(
    index: &Index,
    source: &GraphSource,
    name: &str,
) -> Result<Option<(FactPage, PageFacts)>, EngineError> {
    let Some(path) = index.page_file(name)? else {
        return Ok(None);
    };
    let Some(file) = source.page_at(&path)? else {
        return Ok(None);
    };
    let text = match file.read_text() {
        Ok(text) => text,
        Err(SourceError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    let version = page_version(&text);
    let baseline = index.file_baseline(&path)?.ok_or_else(|| bad_page(name))?;
    if version != version_of_fingerprint(baseline.content_hash()) {
        return Ok(None);
    }
    let metadata = index.page_metadata(name)?.ok_or_else(|| bad_page(name))?;
    let views = index.page_blocks(name)?.ok_or_else(|| bad_page(name))?;
    let facts = PageFacts::extract(&PageDocument::parse(&text));
    if views.len() != facts.blocks().len() {
        return Err(bad_page(name).into());
    }
    let mut blocks: Vec<ContextBlock> = Vec::with_capacity(views.len());
    let mut roots = 0;
    for (view, facts) in views.into_iter().zip(facts.blocks()) {
        if view.preorder() as usize != blocks.len() || view.text() != facts.text() {
            return Err(bad_page(name).into());
        }
        let child_path = if let Some(parent) = view.parent_preorder() {
            let parent = blocks
                .get_mut(parent as usize)
                .ok_or_else(|| bad_page(name))?;
            let mut path = parent.child_path.clone();
            path.push(parent.children.len() as u32);
            parent.children.push(view.preorder());
            path
        } else {
            let path = vec![roots];
            roots += 1;
            path
        };
        blocks.push(ContextBlock {
            block: view,
            child_path,
            editable_text: facts.editable_text(),
            collapsed: collapsed(facts),
            children: Vec::new(),
        });
    }
    Ok(Some((
        FactPage {
            metadata,
            version,
            blocks,
        },
        facts,
    )))
}

fn bad_page(name: &str) -> IndexError {
    IndexError::CorruptRow {
        column: "pages",
        value: name.to_owned(),
    }
}

fn match_facts(facts: &BlockFacts, rules: &PropertyRules) -> MatchFacts {
    let links = facts.content_links();
    let property_tags = facts
        .property("tags")
        .and_then(|property| match property.interpret(rules).value {
            PropertyValue::Refs(names) => Some(names),
            _ => None,
        })
        .unwrap_or_default();
    MatchFacts {
        properties: properties(facts.properties()),
        page_refs: facts.page_refs().to_vec(),
        block_refs: facts.block_refs().to_vec(),
        tags: facts.tags().to_vec(),
        content_page_refs: links.page_refs().to_vec(),
        content_block_refs: links.block_refs().to_vec(),
        content_tags: links.tags().to_vec(),
        property_tags,
        clocks: facts
            .structured_clock_entries()
            .into_iter()
            .map(|clock| ClockFact {
                start: clock.start,
                end: clock.end,
                duration_seconds: clock.duration_seconds,
            })
            .collect(),
        completion_stamps: facts
            .completion_stamps()
            .into_iter()
            .map(str::to_owned)
            .collect(),
    }
}
