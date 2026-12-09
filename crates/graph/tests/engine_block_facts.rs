//! Batch block and flashcard read contracts against literal Markdown.

use jiff::ZonedDateTime;
use logseq_graph::domain::{
    FlashcardQuery, JournalDate, PlanningKind, QueryContext, QueryExpr, SrsConfig,
};
use logseq_graph::engine::{Freshness, Graph};
use logseq_graph::source::GraphSource;
use std::path::Path;

mod support;

use support::TempGraph;

fn context(limit: u32) -> QueryContext {
    QueryContext::new(JournalDate::new(2026, 12, 9).expect("fixture date"), limit)
}

#[test]
fn batch_joins_task_clocks_planning_and_shared_outline_at_one_revision() {
    let fixture = TempGraph::new("task-facts");
    fixture.write(
        "journals/2026_12_09.md",
        "- Projects
  - TODO [#A] Ship [[Roadmap]] #release
    SCHEDULED: <2026-12-09 Wed 09:30 .+1d>
    DEADLINE: <2026-12-11 Fri>
    owner:: [[Alex]]
    owner:: [[Rae]]
    collapsed:: true
    :LOGBOOK:
    CLOCK: [2026-12-09 Wed 08:00]--[2026-12-09 Wed 08:45] => 00:45:00
    CLOCK: [2026-12-09 Wed 09:00]
    :END:
    - TODO Child
",
    );
    let mut graph = Graph::open(fixture.options()).expect("open graph");
    let query = QueryExpr::parse("(task TODO)").expect("task query");
    let answer = graph
        .query_block_facts(&query, &context(2))
        .expect("task facts");
    let batch = answer.value();
    assert_eq!(batch.matches.len(), 2);
    assert_eq!(batch.pages.len(), 1);
    assert!(!batch.truncated);
    let task = &batch.matches[0];
    let page = &batch.pages[task.block.page()];
    assert_eq!(page.metadata.journal_date(), Some(context(1).today()));
    assert_eq!(page.metadata.revision(), answer.meta().revision());
    let scheduled = task
        .block
        .planning(PlanningKind::Scheduled)
        .expect("scheduled");
    assert_eq!(scheduled.day(), 20261209);
    assert_eq!(scheduled.time(), Some((9, 30)));
    assert_eq!(scheduled.repeater(), Some(".+1d"));
    assert_eq!(
        task.block
            .planning(PlanningKind::Deadline)
            .expect("deadline")
            .day(),
        20261211
    );
    let facts = task.facts.as_ref().expect("matched source");
    assert_eq!(facts.page_refs, ["Roadmap", "Alex", "Rae"]);
    assert_eq!(facts.tags, ["release"]);
    assert_eq!(facts.content_page_refs, ["Roadmap"]);
    assert_eq!(facts.content_tags, ["release"]);
    assert!(facts.property_tags.is_empty());
    let owners: Vec<_> = facts
        .properties
        .iter()
        .filter(|prop| prop.key() == "owner")
        .map(|prop| prop.value())
        .collect();
    assert_eq!(owners, ["[[Alex]]", "[[Rae]]"]);
    assert_eq!(facts.clocks.len(), 2);
    assert_eq!(facts.clocks[0].duration_seconds, Some(2700));
    assert_eq!(facts.clocks[1].end, None);
    let preorder = task.block.preorder();
    assert!(page.blocks()[preorder as usize].collapsed);
    assert_eq!(page.ancestors(preorder)[0].block.text(), "Projects");
    assert_eq!(
        page.children(preorder).next().expect("child").block.text(),
        "TODO Child"
    );
    assert!(
        graph
            .query_block_facts(&query, &context(1))
            .expect("bounded read")
            .value()
            .truncated
    );
}

#[test]
fn page_change_paths_are_recognised_without_a_file() {
    for path in ["pages/Removed.md", "journals/Created.MD"] {
        assert!(GraphSource::is_page_path(Path::new(path)));
    }
    for path in [
        "pages/.backup.md",
        "pages/deep/Note.md",
        "logseq/config.edn",
    ] {
        assert!(!GraphSource::is_page_path(Path::new(path)));
    }
}

#[test]
fn an_unprojected_content_change_never_joins_new_facts_to_an_old_match() {
    let fixture = TempGraph::new("facts-revision");
    fixture.write("pages/Tasks.md", "- TODO Task\n  collapsed:: true\n");
    let mut graph = Graph::open(fixture.options()).expect("open graph");
    let query = QueryExpr::parse("(task TODO)").expect("task query");
    let read = |graph: &mut Graph, freshness| {
        graph
            .reads(freshness)
            .query_block_facts(&query, &context(5))
            .expect("facts")
    };
    let before = read(&mut graph, Freshness::LastScan);
    fixture.write("pages/Tasks.md", "- TODO Task\n  collapsed:: false\n");
    let stale = read(&mut graph, Freshness::LastScan);
    assert_eq!(stale.meta().revision(), before.meta().revision());
    assert_eq!(
        stale.value().matches[0].block,
        before.value().matches[0].block
    );
    assert!(stale.value().matches[0].facts.is_none());
    assert!(stale.value().pages.is_empty());
    let after = read(&mut graph, Freshness::VerifyContent);
    assert!(after.meta().revision() > stale.meta().revision());
    assert!(!after.value().pages["Tasks"].blocks()[0].collapsed);
}

#[test]
fn card_projection_and_preview_match_the_version_checked_review_without_writing() {
    const SOURCE: &str =
        "- Parent\n  - Prompt {{cloze hidden}}\n    tags:: card\n    - Answer\n      - Detail\n";
    let fixture = TempGraph::new("card-facts");
    fixture.write("pages/Deck.md", SOURCE);
    let mut graph = Graph::open(fixture.options()).expect("open graph");
    let cards = graph
        .flashcard_facts(
            &FlashcardQuery::parse("").expect("cards query"),
            &context(10),
        )
        .expect("card facts");
    let batch = cards.value();
    assert_eq!(batch.matches.len(), 1);
    let hit = &batch.matches[0];
    let card = hit.facts.as_ref().expect("direct card");
    let page = &batch.pages["Deck"];
    let prompt = &page.blocks()[hit.block.preorder() as usize];
    assert_eq!(prompt.editable_text, "Prompt {{cloze hidden}}");
    assert_eq!(card.clozes[0].answer, "hidden");
    assert_eq!(
        page.ancestors(hit.block.preorder())[0].editable_text,
        "Parent"
    );
    let answer = page.children(hit.block.preorder()).next().expect("answer");
    assert_eq!(answer.editable_text, "Answer");
    assert_eq!(
        page.children(answer.block.preorder())
            .next()
            .expect("detail")
            .editable_text,
        "Detail"
    );
    let now: ZonedDateTime = "2026-12-09T23:00:00-05:00[America/New_York]"
        .parse()
        .expect("review time");
    let config = SrsConfig::default();
    let matrix = graph.card_review_matrix().expect("matrix");
    let preview = card.preview(1, &matrix, config, &now).expect("preview");
    assert_eq!(
        std::fs::read_to_string(fixture.graph_root().join("pages/Deck.md"))
            .expect("unchanged source"),
        SOURCE
    );
    assert_eq!(
        graph.card_review_matrix().expect("unchanged matrix"),
        matrix
    );
    let written = graph
        .review_card("Deck", &prompt.child_path, &page.version, 1, config, &now)
        .expect("write review");
    assert_eq!(written.value(), &preview);
}
