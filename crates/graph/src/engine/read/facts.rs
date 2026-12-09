use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use crate::document::{BlockFacts, PageDocument, PageFacts, PropertyRules};
use crate::domain::{
    page_name_key, BlockFactsBatch, CardMatchFacts, ClockFact, ClozeFact, ContextBlock, FactPage,
    FlashcardQuery, GraphMetadata, MatchFacts, MatchedBlock, PropertyValue, QueryBlock,
    QueryContext, QueryError, QueryExpr, QueryOutcome, Read,
};
use crate::engine::pool::lock;
use crate::engine::snapshot::{collapsed, properties, version_of_fingerprint};
use crate::engine::{EngineError, Graph, Reads};
use crate::index::{FactPageRevision, Index, IndexError, QueryExecError};
use crate::source::{content_fingerprint, GraphSource, SourceError};

use super::search::execute_query;

#[derive(Debug, Default)]
pub(in crate::engine) struct FactPages {
    parsed: HashMap<String, CachedPage>,
    incremental: Option<CachedQuery>,
}

#[derive(Debug)]
struct CachedPage {
    indexed: FactPageRevision,
    page: FactPage,
    parsed: PageFacts,
    matches: Vec<OnceLock<MatchFacts>>,
}

#[derive(Debug)]
struct CachedQuery {
    expr: QueryExpr,
    graph: GraphMetadata,
    pages: HashMap<String, JoinedPage>,
}

#[derive(Debug, Default)]
struct JoinedPage {
    matches: Vec<MatchedBlock<MatchFacts>>,
    page: Option<FactPage>,
}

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
        if context.limit() == u32::MAX && page_local(expr) {
            let cache = Arc::clone(&self.graph.fact_pages);
            self.graph.read_answer(self.freshness, |index, source| {
                incremental_facts(index, source, expr, context, &mut lock(&cache).incremental)
            })
        } else {
            self.project_facts(expr, context, |_, facts, _| Some(facts.clone()))
        }
    }

    /// Like [`Graph::flashcard_facts`], using this read's freshness policy.
    pub fn flashcard_facts(
        &mut self,
        query: &FlashcardQuery,
        context: &QueryContext,
    ) -> Result<Read<BlockFactsBatch<CardMatchFacts>>, EngineError> {
        self.project_facts(query.expression(), context, |parsed, facts, rules| {
            let card = parsed.flashcard(rules)?;
            Some(CardMatchFacts {
                block: facts.clone(),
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
        project: impl Fn(&BlockFacts, &MatchFacts, &PropertyRules) -> Option<T>,
    ) -> Result<Read<BlockFactsBatch<T>>, EngineError> {
        let cache = Arc::clone(&self.graph.fact_pages);
        self.graph.read_answer(self.freshness, |index, source| {
            let answer = execute_query(index, source, expr, context)?;
            let QueryOutcome::Blocks(blocks) = answer.outcome else {
                return Err(QueryError::Unsupported {
                    form: "page-level query for block facts".to_owned(),
                }
                .into());
            };
            let mut by_page = HashMap::<_, Vec<_>>::new();
            for (position, block) in blocks.iter().enumerate() {
                by_page.entry(block.page()).or_default().push(position);
            }
            let mut facts: Vec<Option<T>> = (0..blocks.len()).map(|_| None).collect();
            let mut pages = BTreeMap::new();
            let mut cache = lock(&cache);
            let mut previous = HashMap::with_capacity(by_page.len());
            std::mem::swap(&mut cache.parsed, &mut previous);
            if index.configuration_matches(source.signature())? {
                let rows =
                    index.fact_page_revisions(by_page.keys().map(|name| page_name_key(name)))?;
                let reads = read_sources(source, &rows, |row| {
                    previous
                        .get(&row.name)
                        .is_some_and(|entry| entry.indexed == *row)
                });
                for (indexed, checked) in rows.into_iter().zip(reads) {
                    let name = &indexed.name;
                    let positions = by_page.get(name.as_str()).ok_or_else(|| bad_page(name))?;
                    let entry = match checked? {
                        CheckedPage::Stale => continue,
                        CheckedPage::Unchanged => {
                            previous.remove(name).ok_or_else(|| bad_page(name))?
                        }
                        CheckedPage::New(text) => read_fact_page(index, indexed, &text)?,
                    };
                    for &position in positions {
                        let preorder = blocks[position].preorder() as usize;
                        let block = entry
                            .parsed
                            .blocks()
                            .get(preorder)
                            .ok_or_else(|| bad_page(&entry.indexed.name))?;
                        let rules = source.property_rules();
                        let matched =
                            entry.matches[preorder].get_or_init(|| match_facts(block, rules));
                        facts[position] = project(block, matched, rules);
                    }
                    pages.insert(entry.indexed.name.clone(), entry.page.clone());
                    cache.parsed.insert(entry.indexed.name.clone(), entry);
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

// Membership and default ordering must depend only on the page's own projection, not on
// other pages, the query date, or graph-wide ordering and truncation.
fn page_local(expr: &QueryExpr) -> bool {
    match expr {
        QueryExpr::Task(_) | QueryExpr::Priority(_) | QueryExpr::Page(_) | QueryExpr::Journal => {
            true
        }
        QueryExpr::And(children) | QueryExpr::Or(children) => children.iter().all(page_local),
        QueryExpr::Not(inner) => page_local(inner),
        _ => false,
    }
}

fn incremental_facts(
    index: &Index,
    source: &GraphSource,
    expr: &QueryExpr,
    context: &QueryContext,
    cache: &mut Option<CachedQuery>,
) -> Result<BlockFactsBatch, EngineError> {
    let graph = index.metadata()?;
    if !index.configuration_matches(source.signature())? {
        *cache = None;
        let answer = execute_query(index, source, expr, context)?;
        let blocks = query_blocks(answer.outcome)?;
        return Ok(BlockFactsBatch {
            matches: blocks.into_iter().map(without_facts).collect(),
            pages: BTreeMap::new(),
            truncated: answer.truncated,
        });
    }
    let previous = cache.take().filter(|entry| {
        entry.expr == *expr
            && entry.graph.instance_id() == graph.instance_id()
            && entry.graph.revision() <= graph.revision()
    });
    let after = previous.as_ref().map(|entry| entry.graph.revision());
    let mut old = previous.map_or_else(HashMap::new, |entry| entry.pages);
    let mut changed = HashMap::<String, JoinedPage>::new();
    let mut truncated = false;
    if after != Some(graph.revision()) {
        let answer = match after {
            Some(revision) => index
                .query_since_page_revision(expr, context, revision)
                .map_err(|error| match error {
                    QueryExecError::Query(error) => EngineError::Query(error),
                    QueryExecError::Index(error) => EngineError::Index(error),
                })?,
            None => execute_query(index, source, expr, context)?,
        };
        truncated = answer.truncated;
        if truncated && after.is_some() {
            return incremental_facts(index, source, expr, context, cache);
        }
        for block in query_blocks(answer.outcome)? {
            changed
                .entry(block.page().to_owned())
                .or_default()
                .matches
                .push(without_facts(block));
        }
    }

    let rows: Vec<_> = index
        .all_fact_page_revisions()?
        .into_iter()
        .filter(|row| {
            changed.contains_key(&row.name)
                || after
                    .is_some_and(|revision| row.revision <= revision && old.contains_key(&row.name))
        })
        .collect();
    let reads = read_sources(source, &rows, |row| {
        after.is_some_and(|revision| row.revision <= revision)
            && old.get(&row.name).is_some_and(|entry| entry.page.is_some())
    });
    let batch = join_changed_pages(index, source, rows, reads, &mut old, &mut changed)?;
    let truncated = truncated || batch.matches.len() > context.limit() as usize;
    if truncated && after.is_some() {
        return incremental_facts(index, source, expr, context, cache);
    }
    *cache = (!truncated).then(|| CachedQuery {
        expr: expr.clone(),
        graph,
        pages: changed,
    });
    Ok(BlockFactsBatch { truncated, ..batch })
}

fn join_changed_pages(
    index: &Index,
    source: &GraphSource,
    rows: Vec<FactPageRevision>,
    reads: Vec<Result<CheckedPage, SourceError>>,
    old: &mut HashMap<String, JoinedPage>,
    changed: &mut HashMap<String, JoinedPage>,
) -> Result<BlockFactsBatch, EngineError> {
    let mut pages = Vec::with_capacity(rows.len());
    let mut matches = Vec::new();
    for (row, checked) in rows.into_iter().zip(reads) {
        let name = row.name.clone();
        let mut entry = changed
            .remove(&name)
            .or_else(|| old.remove(&name))
            .ok_or_else(|| bad_page(&name))?;
        match checked? {
            CheckedPage::Stale => matches.extend(
                entry
                    .matches
                    .iter()
                    .map(|hit| without_facts(hit.block.clone())),
            ),
            checked => {
                if let CheckedPage::New(text) = checked {
                    let parsed = read_fact_page(index, row, &text)?;
                    for hit in &mut entry.matches {
                        let facts = parsed
                            .parsed
                            .blocks()
                            .get(hit.block.preorder() as usize)
                            .ok_or_else(|| bad_page(&name))?;
                        hit.facts = Some(match_facts(facts, source.property_rules()));
                    }
                    entry.page = Some(parsed.page);
                }
                if let Some(page) = &entry.page {
                    pages.push((name.clone(), page.clone()));
                }
                matches.extend_from_slice(&entry.matches);
            }
        }
        changed.insert(name, entry);
    }
    Ok(BlockFactsBatch {
        matches,
        pages: pages.into_iter().collect(),
        truncated: false,
    })
}

fn query_blocks(outcome: QueryOutcome) -> Result<Vec<QueryBlock>, QueryError> {
    match outcome {
        QueryOutcome::Blocks(blocks) => Ok(blocks),
        QueryOutcome::Pages(_) => Err(QueryError::Unsupported {
            form: "page-level query for block facts".to_owned(),
        }),
    }
}

fn without_facts(block: QueryBlock) -> MatchedBlock<MatchFacts> {
    MatchedBlock { block, facts: None }
}

enum CheckedPage {
    Stale,
    Unchanged,
    New(String),
}

fn read_sources(
    source: &GraphSource,
    rows: &[FactPageRevision],
    cached: impl Fn(&FactPageRevision) -> bool + Sync,
) -> Vec<Result<CheckedPage, SourceError>> {
    fn read(
        source: &GraphSource,
        row: &FactPageRevision,
        hit: bool,
    ) -> Result<CheckedPage, SourceError> {
        let text = if hit {
            source.read_indexed_page(&row.path)
        } else {
            read_page(source, row)
        }?;
        Ok(match text {
            Some(text) if content_fingerprint(&text) == row.fingerprint => {
                if hit {
                    CheckedPage::Unchanged
                } else {
                    CheckedPage::New(text)
                }
            }
            _ => CheckedPage::Stale,
        })
    }

    fn read_page(
        source: &GraphSource,
        row: &FactPageRevision,
    ) -> Result<Option<String>, SourceError> {
        // Check the actual bytes even on a cache hit: timestamps can be restored.
        let Some(file) = source.page_at(&row.path)? else {
            return Ok(None);
        };
        match file.read_text() {
            Ok(text) => Ok(Some(text)),
            Err(SourceError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    let workers = std::thread::available_parallelism().map_or(1, |count| count.get().min(4));
    let chunk = rows.len().div_ceil(workers).max(512);
    if rows.len() <= chunk {
        return rows
            .iter()
            .map(|row| read(source, row, cached(row)))
            .collect();
    }
    let mut results = Vec::new();
    results.resize_with(rows.len(), || Ok(CheckedPage::Stale));
    std::thread::scope(|scope| {
        for (rows, output) in rows.chunks(chunk).zip(results.chunks_mut(chunk)) {
            let cached = &cached;
            scope.spawn(move || {
                for (row, slot) in rows.iter().zip(output) {
                    *slot = read(source, row, cached(row));
                }
            });
        }
    });
    results
}

fn read_fact_page(
    index: &Index,
    indexed: FactPageRevision,
    text: &str,
) -> Result<CachedPage, EngineError> {
    let name = &indexed.name;
    let version = version_of_fingerprint(indexed.fingerprint);
    let metadata = index.page_metadata(name)?.ok_or_else(|| bad_page(name))?;
    let views = index.page_blocks(name)?.ok_or_else(|| bad_page(name))?;
    let facts = PageFacts::extract(&PageDocument::parse(text));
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
    Ok(CachedPage {
        indexed,
        matches: (0..blocks.len()).map(|_| OnceLock::new()).collect(),
        page: FactPage {
            metadata,
            version,
            blocks: blocks.into(),
        },
        parsed: facts,
    })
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
