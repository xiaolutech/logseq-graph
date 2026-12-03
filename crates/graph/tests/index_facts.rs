//! Content-fact projection through the public index API.
//!
//! The index stores page and block properties, page refs, block refs, and tags, but this slice adds
//! no read path for them: the query API and the facade are the next slice. So the stored row
//! contents are asserted in the `index` unit tests, where SQL is allowed, and these tests assert
//! what a caller can observe today:
//!
//! - a page full of facts projects like any other page and reads back with the same structure,
//! - whole-page replacement still holds when the only change is a fact,
//! - page-level facts need no block,
//! - a page that is too deep, or very wide, is handled by an iterative walk and an iterative fact
//!   extraction rather than by the thread stack.

use logseq_graph::document::{parse, Block, Embed, PageFacts};
use logseq_graph::domain::BlockMarker;
use logseq_graph::domain::BlockNode;
use logseq_graph::index::{BlockReferenceFacts, Index, IndexError, MAX_BLOCK_DEPTH};

mod support;
use support::document_fixture;

/// A page from the predecessor implementation: real text with properties, refs, tags, and code.
const PARSER_FIXTURE: &str = document_fixture!("predecessor-fixture-parser.md");

fn open() -> Index {
    Index::open_in_memory().expect("open index")
}

#[test]
fn unresolved_embed_cycles_and_asset_targets_are_projected_without_following_them() {
    const UUID: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    let mut index = open();
    let source = concat!(
        "- [[Only linked]] {{embed [[B]]}} {{embed [[Missing 目标]]}} #tag\n",
        "  {{embed ((AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA))}} {{embed [[b]]}}\n",
        "  [PDF](../assets/图%20ß.pdf) ![same](assets/./图%20ß.pdf#image)\n",
        "  [local](./docs/other.pdf) [board](../whiteboards/Board.edn)\n",
        "  [different case](../assets/图%20ß.PDF)\n",
        "  [outside](../../outside.pdf) [outside](assets/../../outside) [url](https://example.org/asset)\n",
        "  [outside](/tmp/outside.pdf) [outside](file:///tmp/outside.pdf)\n",
        "- empty\n",
    );
    support::project(&mut index, "A", &parse(source)).expect("project A");
    support::project(
        &mut index,
        "B",
        &parse(&format!(
            "- {{{{embed [[A]]}}}}\n  id:: {UUID}\n  {{{{embed (({UUID}))}}}}\n"
        )),
    )
    .expect("project B");

    assert_eq!(
        index.block_reference_facts("a", 0).expect("read A"),
        Some(BlockReferenceFacts {
            embeds: vec![
                Embed::Page("b".to_owned()),
                Embed::Page("missing 目标".to_owned()),
                Embed::Block(UUID.to_owned()),
            ],
            assets: [
                "assets/图%20ß.pdf",
                "pages/docs/other.pdf",
                "whiteboards/Board.edn",
                "assets/图%20ß.PDF",
            ]
            .map(str::to_owned)
            .to_vec(),
        }),
    );
    assert_eq!(
        index.block_reference_facts("b", 0).expect("read B"),
        Some(BlockReferenceFacts {
            embeds: vec![Embed::Page("a".to_owned()), Embed::Block(UUID.to_owned())],
            assets: Vec::new(),
        }),
    );
    assert_eq!(
        index
            .block_reference_facts("a", 1)
            .expect("read empty block"),
        Some(BlockReferenceFacts::default()),
    );
    for (page, preorder) in [("a", 2), ("missing 目标", 0), ("not found", 0)] {
        assert_eq!(
            index.block_reference_facts(page, preorder).expect("absent"),
            None
        );
    }
    for (target, count) in [
        ("only linked", 1),
        ("missing 目标", 1),
        ("tag", 1),
        (UUID, 2),
    ] {
        assert_eq!(index.backlinks(target).expect("backlinks").len(), count);
        assert_eq!(index.page_file(target).expect("page file"), None);
    }
    support::project(&mut index, "A", &parse("- replacement\n")).expect("replace A");
    assert_eq!(
        index
            .block_reference_facts("a", 0)
            .expect("read replacement"),
        Some(BlockReferenceFacts::default()),
    );
    assert!(index
        .backlinks("Missing 目标")
        .expect("backlinks")
        .is_empty());
}

#[test]
fn property_lines_round_trip_and_only_official_refs_link_back() {
    let graph = support::TempGraph::new("projected-property-lines");
    let source = concat!(
        "preamble:: page\n\n",
        "- type:: book\n",
        "  k:: [[Old]]\n  K:: [[New]]\n",
        "  empty::\n  done:: true\n  n:: 42\n",
        "  quoted:: \"[[No Ref]]\"\n  ignored:: [[Literal]]\n",
        "  tags:: one, [[Two]]\n  authors:: Alice, Bob\n",
        "  related:: prose #tg\n  #content\n",
        "  ```\n  fenced:: [[Hidden]]\n  ```\n",
    );
    graph.write("pages/probe.md", source);
    graph.write("pages/type.md", "- target\n");
    graph.write_config(
        "{:ignored-page-references-keywords #{\"ignored\"} :property/separated-by-commas #{:authors}}",
    );
    let mut opened = graph.open();
    let reread =
        std::fs::read_to_string(graph.graph_root().join("pages/probe.md")).expect("source");
    assert_eq!(reread, source);
    let facts = PageFacts::extract(&parse(&reread));
    let raw = |properties: &[logseq_graph::document::Property]| {
        properties
            .iter()
            .map(|p| (p.line(), p.key().to_owned(), p.value().to_owned()))
            .collect::<Vec<_>>()
    };
    let expected = |rows: &[(usize, &str, &str)]| {
        rows.iter()
            .map(|(line, key, value)| (*line, (*key).to_owned(), (*value).to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        raw(facts.properties()),
        expected(&[(0, "preamble", "page")])
    );
    assert_eq!(
        raw(facts.blocks()[0].properties()),
        expected(&[
            (2, "type", "book"),
            (3, "k", "[[Old]]"),
            (4, "K", "[[New]]"),
            (5, "empty", ""),
            (6, "done", "true"),
            (7, "n", "42"),
            (8, "quoted", "\"[[No Ref]]\""),
            (9, "ignored", "[[Literal]]"),
            (10, "tags", "one, [[Two]]"),
            (11, "authors", "Alice, Bob"),
            (12, "related", "prose #tg"),
        ])
    );
    let pages = opened.pages().expect("pages");
    let matching: Vec<_> = pages
        .value()
        .iter()
        .filter(|p| p.name() == "type")
        .collect();
    assert_eq!(matching.len(), 1);
    assert!(matching[0].has_file());
    for target in [
        "type", "k", "Old", "New", "empty", "n", "quoted", "ignored", "Literal", "one", "Two",
        "authors", "Alice", "Bob", "related", "tg", "content",
    ] {
        let backlinks = opened.backlinks(target).expect("backlinks");
        assert_eq!(backlinks.value().len(), 1, "{target}");
        let backlink = &backlinks.value()[0];
        assert_eq!(
            (backlink.page(), backlink.preorder()),
            ("probe", 0),
            "{target}"
        );
        assert!(!backlink.pre_block(), "{target}");
    }
    let preamble = opened.backlinks("preamble").expect("preamble backlink");
    assert!(preamble.value()[0].pre_block());
    assert_eq!(
        opened
            .tags()
            .expect("tags")
            .value()
            .iter()
            .map(|tag| tag.name())
            .collect::<Vec<_>>(),
        ["content"],
    );
    for target in ["book", "done", "true", "42", "No Ref", "fenced", "Hidden"] {
        assert!(
            opened
                .backlinks(target)
                .expect("backlinks")
                .value()
                .is_empty(),
            "{target}"
        );
    }
}

/// `(preorder, depth, sibling_index, marker)` of every block of a parsed document, in preorder.
fn expected_shape(blocks: &[Block]) -> Vec<(u32, u32, u32, BlockMarker)> {
    fn visit(blocks: &[Block], depth: u32, out: &mut Vec<(u32, u32, u32, BlockMarker)>) {
        for (sibling_index, block) in blocks.iter().enumerate() {
            let preorder = out.len() as u32;
            out.push((preorder, depth, sibling_index as u32, block.marker()));
            visit(block.children(), depth + 1, out);
        }
    }
    let mut out = Vec::new();
    visit(blocks, 0, &mut out);
    out
}

/// The same shape, read from a projected page tree.
fn stored_shape(blocks: &[BlockNode]) -> Vec<(u32, u32, u32, BlockMarker)> {
    fn visit(blocks: &[BlockNode], out: &mut Vec<(u32, u32, u32, BlockMarker)>) {
        for block in blocks {
            out.push((
                block.preorder(),
                block.depth(),
                block.sibling_index(),
                block.marker(),
            ));
            visit(block.children(), out);
        }
    }
    let mut out = Vec::new();
    visit(blocks, &mut out);
    out
}

#[test]
fn a_page_full_of_facts_reads_back_with_the_same_structure() {
    let mut index = open();
    let document = parse(PARSER_FIXTURE);

    // The fixture must actually carry facts, or this test would only prove that a page without any
    // projects. It has more than one block too, so the shape comparison is not trivially empty.
    let facts = PageFacts::extract(&document);
    assert!(
        !facts.properties().is_empty(),
        "the fixture must have page properties"
    );
    assert!(
        facts
            .blocks()
            .iter()
            .any(|block| !block.page_refs().is_empty() || !block.tags().is_empty()),
        "the fixture must reference or tag something"
    );
    assert!(facts.blocks().len() > 1, "the fixture must have blocks");

    support::project(&mut index, "fixture", &document).expect("replace page");

    let tree = index
        .page_tree("fixture")
        .expect("query page tree")
        .expect("page exists");
    assert_eq!(tree.page().block_count(), facts.blocks().len() as u32);
    assert_eq!(
        stored_shape(tree.blocks()),
        expected_shape(document.blocks())
    );
}

#[test]
fn replacing_a_page_whose_only_change_is_a_fact_keeps_its_structure() {
    let mut index = open();
    support::project(
        &mut index,
        "page",
        &parse("title:: first\n\n- a #one [[One]]\n\t- b\n"),
    )
    .expect("first replacement");

    let metadata = support::project(
        &mut index,
        "page",
        &parse("title:: second\n\n- a #two [[Two]]\n\t- b\n"),
    )
    .expect("second replacement");

    // The old page, facts included, is gone and the new one was written by one write: a leftover
    // fact row would have needed a second write to appear, and this revision says there was none.
    assert_eq!(metadata.revision(), 2);
    let tree = index
        .page_tree("second")
        .expect("query page tree")
        .expect("page exists");
    assert_eq!(tree.page().revision(), 2);
    assert_eq!(tree.page().block_count(), 2);
    assert_eq!(
        stored_shape(tree.blocks()),
        [
            (0, 0, 0, BlockMarker::Bullet),
            (1, 1, 0, BlockMarker::Bullet)
        ]
    );
}

#[test]
fn page_facts_need_no_block() {
    let mut index = open();
    support::project(
        &mut index,
        "metadata",
        &parse("title:: properties only\ntags:: alpha, beta\n\n"),
    )
    .expect("replace page");

    let tree = index
        .page_tree("properties only")
        .expect("query page tree")
        .expect("page exists");
    assert_eq!(tree.page().block_count(), 0);
    assert!(tree.blocks().is_empty());
}

#[test]
fn a_deep_page_with_facts_on_every_block_is_rejected_without_writing() {
    // Facts are extracted before the depth limit is checked, so this also proves the extraction
    // itself is iterative: a 10000-level document must not overflow the thread stack on the way to
    // the structured rejection.
    const LEVELS: usize = 10_000;
    let mut source = String::new();
    for depth in 0..LEVELS {
        source.push_str(&"\t".repeat(depth));
        source.push_str("- nested #deep [[Deep Page]]\n");
    }
    let document = parse(&source);
    let mut index = open();

    let error = support::project(&mut index, "deep", &document)
        .expect_err("a page deeper than the limit is rejected");
    match error {
        IndexError::TooDeep { depth, limit } => {
            assert_eq!(depth, MAX_BLOCK_DEPTH + 1);
            assert_eq!(limit, MAX_BLOCK_DEPTH);
        }
        other => panic!("expected a depth limit error, got {other:?}"),
    }

    assert_eq!(index.metadata().expect("read metadata").revision(), 0);
    assert!(index.page_tree("deep").expect("query page tree").is_none());

    drop(document);
}

#[test]
fn many_facts_in_one_page_are_written_by_one_replacement() {
    // Every block carries a tag and a ref, so a page replacement inserts three fact rows per block.
    // The claim is that this is still one transaction with one revision, not that it is fast.
    const BLOCKS: usize = 2_000;
    let mut source = String::new();
    for block in 0..BLOCKS {
        source.push_str(&format!("- block {block} #tag{block} [[Page {block}]]\n"));
    }
    let mut index = open();

    let metadata = support::project(&mut index, "wide", &parse(&source)).expect("replace page");

    assert_eq!(metadata.revision(), 1);
    let tree = index
        .page_tree("wide")
        .expect("query page tree")
        .expect("page exists");
    assert_eq!(tree.page().block_count(), BLOCKS as u32);
    assert_eq!(tree.page().revision(), 1);
}

#[test]
fn a_page_of_tasks_projects_like_any_other_and_a_changed_text_moves_its_ids() {
    // A task marker and a priority are facts read out of block text, so a task page is an ordinary
    // page: the words stay in the text a read hands back, the structure is the text's own, and a
    // replacement behaves like any other page's. The two columns those facts are stored in have no
    // public read path yet, so what this asserts through the public API is what a caller can see.
    let mut index = open();
    let before = "- TODO [#A] buy milk\n\t- DOING [#B] write it\n- plain\n";
    let ephemeral_ids = |index: &Index| -> Vec<Option<String>> {
        index
            .page_blocks("tasks")
            .expect("read blocks")
            .expect("page exists")
            .iter()
            .map(|block| block.ephemeral_id().map(|id| id.as_str().to_owned()))
            .collect()
    };

    support::project(&mut index, "tasks", &parse(before)).expect("first projection");
    let texts: Vec<String> = index
        .page_blocks("tasks")
        .expect("read blocks")
        .expect("page exists")
        .iter()
        .map(|block| block.text().to_owned())
        .collect();
    assert_eq!(
        texts,
        ["TODO [#A] buy milk", "DOING [#B] write it", "plain"]
    );
    let first_ids = ephemeral_ids(&index);
    assert!(
        first_ids.iter().all(Option::is_some),
        "every block of this page states no id::, so each answers an ephemeral one"
    );

    // The same bytes are the same blocks, so a re-projection reuses the ids it already minted.
    support::project(&mut index, "tasks", &parse(before)).expect("second projection");
    assert_eq!(ephemeral_ids(&index), first_ids);

    // Changed text replaces the row set. The blocks whose text changed mint, so their old ids stop
    // naming anything; `plain` did not change, so it keeps its id under its new parent.
    let metadata = support::project(
        &mut index,
        "tasks",
        &parse("- DONE [#C] buy milk\n\t- plain\n"),
    )
    .expect("third projection");
    assert_eq!(metadata.revision(), 3);
    let replaced = ephemeral_ids(&index);
    assert!(
        replaced[0].is_some() && !first_ids.contains(&replaced[0]),
        "the edited block mints a new ephemeral id: {replaced:?}"
    );
    assert_eq!(
        replaced[1], first_ids[2],
        "the unchanged block keeps its id"
    );
    let texts: Vec<String> = index
        .page_blocks("tasks")
        .expect("read blocks")
        .expect("page exists")
        .iter()
        .map(|block| block.text().to_owned())
        .collect();
    assert_eq!(texts, ["DONE [#C] buy milk", "plain"]);
}
