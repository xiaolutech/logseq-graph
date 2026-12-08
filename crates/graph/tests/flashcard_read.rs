//! Flashcard macro queries through discovery, projection, the executor, and the graph facade.

use logseq_graph::document::{parse, PageFacts};
use logseq_graph::domain::{
    FlashcardQuery, JournalDate, QueryBlock, QueryContext, QueryError, QueryOutcome, QueryResult,
};
use logseq_graph::engine::{EngineError, Freshness, Graph};
use logseq_graph::source::GraphSource;

mod support;

use support::TempGraph;

fn context(limit: u32) -> QueryContext {
    QueryContext::new(JournalDate::new(2026, 12, 8).expect("day"), limit)
}

fn fixture() -> TempGraph {
    let graph = TempGraph::new("flashcard-read");
    graph.write(
        "pages/deck.md",
        concat!(
            "- algebra [[math]] #card\n",
            "  topic:: math\n",
            "  card-repeats:: 2\n",
            "  - a child is not a card by inheritance\n",
            "- beta [[card]]\n",
            "  topic:: math\n",
            "  card-repeats:: 1\n",
            "- gamma #[[CARD]]\n",
            "  topic:: other\n",
            "  card-repeats:: 5\n",
            "- {{cloze #card}} is only a macro argument\n",
            "- property-marked\n",
            "  note:: [[card]]\n",
        ),
    );
    graph.write(
        "pages/card.md",
        "- an ordinary block on the card page\n- delta #card\n",
    );
    graph.write("pages/math.md", "- an ordinary block on the math page\n");
    graph
}

fn blocks(result: QueryResult) -> Vec<QueryBlock> {
    match result.outcome() {
        QueryOutcome::Blocks(blocks) => blocks.clone(),
        QueryOutcome::Pages(pages) => panic!("cards answered {} pages", pages.len()),
    }
}

fn positions(result: QueryResult) -> Vec<(String, u32)> {
    blocks(result)
        .into_iter()
        .map(|block| (block.page().to_owned(), block.preorder()))
        .collect()
}

fn query(graph: &mut Graph, body: &str, limit: u32) -> QueryResult {
    let query = FlashcardQuery::parse(body).expect("parse cards query");
    graph
        .flashcards(&query, &context(limit))
        .unwrap_or_else(|error| panic!("cards query {body:?}: {error}"))
        .into_value()
}

#[test]
fn an_empty_query_selects_only_direct_card_references() {
    let fixture = fixture();
    let mut graph = fixture.open();
    let all = positions(query(&mut graph, "", 20));
    assert_eq!(
        all,
        [
            ("card".to_owned(), 1),
            ("deck".to_owned(), 0),
            ("deck".to_owned(), 2),
            ("deck".to_owned(), 3),
            ("deck".to_owned(), 5),
        ],
        "no inherited child, macro argument, or unmarked block on the card page"
    );
    assert_eq!(positions(query(&mut graph, "[[card]]", 20)), all);
    assert_eq!(
        positions(query(&mut graph, "math", 20)),
        [("deck".to_owned(), 0)],
        "a bare page filter retains only the direct card, not its child or the page's own blocks"
    );
}

#[test]
fn filters_sorting_limits_and_complete_macros_use_the_ordinary_query_contract() {
    let fixture = fixture();
    let mut graph = fixture.open();
    assert_eq!(
        positions(query(&mut graph, "(property topic math)", 20)),
        [("deck".to_owned(), 0), ("deck".to_owned(), 2)]
    );
    assert_eq!(
        positions(query(
            &mut graph,
            "(property topic math) (sort-by card-repeats asc)",
            20,
        )),
        [("deck".to_owned(), 2), ("deck".to_owned(), 0)]
    );

    let limited = query(&mut graph, "", 2);
    assert!(limited.truncated());
    assert_eq!(
        positions(limited),
        [("card".to_owned(), 1), ("deck".to_owned(), 0)]
    );

    let read = graph
        .cards(
            "{{cards (property topic math) (sort-by card-repeats asc)}}",
            &context(20),
        )
        .expect("complete cards macro")
        .into_value();
    assert_eq!(
        positions(read),
        [("deck".to_owned(), 2), ("deck".to_owned(), 0)]
    );

    let read = graph
        .reads(Freshness::CheckNow)
        .cards("{{cards}}", &context(1))
        .expect("builder cards read")
        .into_value();
    assert!(read.truncated());
    assert_eq!(positions(read), [("card".to_owned(), 1)]);
}

#[test]
fn a_sort_alone_orders_every_card() {
    let fixture = fixture();
    let mut graph = fixture.open();
    let sorted = positions(query(&mut graph, "(sort-by card-repeats asc)", 20));
    assert_eq!(
        sorted.len(),
        5,
        "every card, not a syntax error: {sorted:?}"
    );
    let repeated = [2, 0, 3].map(|preorder| ("deck".to_owned(), preorder));
    assert_eq!(
        sorted
            .iter()
            .filter(|position| repeated.contains(position))
            .collect::<Vec<_>>(),
        repeated.iter().collect::<Vec<_>>(),
        "cards stating card-repeats are in ascending order"
    );
}

#[test]
fn property_markers_follow_the_interpreted_property_references() {
    let graph = TempGraph::new("flashcard-property-markers");
    graph.write(
        "pages/deck.md",
        concat!(
            "- tagged\n",
            "  tags:: card\n",
            "- quoted\n",
            "  note:: \"[[card]]\"\n",
        ),
    );
    let mut graph = graph.open();
    assert_eq!(
        positions(query(&mut graph, "", 20)),
        [("deck".to_owned(), 0)]
    );
}

#[test]
fn the_accessor_and_the_cards_query_share_the_configured_property_rules() {
    let graph = TempGraph::new("flashcard-configured-rules");
    let source = "- tagged\n  tags:: card\n- linked [[card]]\n";
    graph.write("pages/deck.md", source);
    graph.write_config("{:ignored-page-references-keywords #{\"tags\"}}");
    let rules = GraphSource::open(graph.graph_root()).expect("source");
    let facts = PageFacts::extract(&parse(source));
    let marked = facts
        .blocks()
        .iter()
        .map(|block| block.flashcard(rules.property_rules()).is_some())
        .collect::<Vec<_>>();
    assert_eq!(
        marked,
        [false, true],
        "a literal `tags::` value is not a marker"
    );
    let mut graph = graph.open();
    assert_eq!(
        positions(query(&mut graph, "", 20)),
        [("deck".to_owned(), 1)]
    );
}

#[test]
fn malformed_queries_and_dynamic_templates_are_errors_before_a_scan() {
    let fixture = fixture();
    let mut graph = fixture.open();
    let before = graph.metadata().expect("metadata").value().revision();
    fixture.write("pages/late.md", "- late #card\n");

    for text in ["{{cards (and)}}", "{{cards (page <% today %>)}}", "{{cards"] {
        assert!(matches!(
            graph.cards(text, &context(20)),
            Err(EngineError::Query(QueryError::Syntax { .. }))
                | Err(EngineError::Query(QueryError::Unsupported { .. }))
        ));
    }
    let after = graph.metadata().expect("metadata").value().revision();
    assert_eq!(before, after, "rejected macros must not trigger a scan");
}
