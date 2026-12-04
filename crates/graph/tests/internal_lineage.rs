//! Identity continuity carried by internal writes rather than inferred from two page readings.
//!
//! Repeated text and marker-only edits are the cases where conservative external alignment must
//! abstain but the edit itself knows exactly which block survived. These tests go through the public
//! write APIs and compare selectors before and after the committed projection.

use logseq_graph::domain::{BlockMarker, BlockSelector, PageCommit, PageOperation};
use logseq_graph::engine::{Graph, MoveTarget};

mod support;

use support::{selector_at, TempGraph};

fn open(source: &str) -> (TempGraph, Graph) {
    let fixture = TempGraph::new("internal-lineage");
    fixture.write("pages/alpha.md", source);
    let graph = fixture.open();
    (fixture, graph)
}

fn selectors(graph: &mut Graph, count: u32) -> Vec<BlockSelector> {
    (0..count)
        .map(|preorder| selector_at(graph, "alpha", preorder))
        .collect()
}

#[test]
fn same_text_headings_keep_their_ids_when_a_batch_exchanges_their_levels() {
    let (fixture, mut graph) = open("# Notes\n## Notes\n");
    let before = selectors(&mut graph, 2);
    let base = graph
        .page_snapshot("alpha")
        .expect("read page snapshot")
        .into_value()
        .expect("alpha exists")
        .version()
        .clone();

    graph
        .commit_page(&PageCommit::new(
            "alpha",
            base,
            vec![
                PageOperation::SetMarker {
                    block: vec![0],
                    marker: BlockMarker::Heading { level: 2 },
                },
                PageOperation::SetMarker {
                    block: vec![1],
                    marker: BlockMarker::Heading { level: 1 },
                },
            ],
        ))
        .expect("exchange heading levels in one batch");

    assert_eq!(
        std::fs::read_to_string(fixture.graph_root().join("pages/alpha.md"))
            .expect("read edited page"),
        "## Notes\n# Notes\n"
    );
    assert_eq!(selectors(&mut graph, 2), before);
}

#[test]
fn moving_the_second_identical_block_preserves_which_twin_each_id_names() {
    let (_fixture, mut graph) = open("- same\n- same\n- tail\n");
    let before = selectors(&mut graph, 3);

    graph
        .move_block(&before[1], MoveTarget::Before(before[0].clone()))
        .expect("move the second twin before the first");

    assert_eq!(
        selectors(&mut graph, 3),
        vec![before[1].clone(), before[0].clone(), before[2].clone()]
    );
}

#[test]
fn inserting_an_identical_sibling_keeps_survivor_ids_and_mints_only_the_new_block() {
    let (_fixture, mut graph) = open("- same\n- tail\n");
    let before = selectors(&mut graph, 2);

    let inserted = graph
        .insert_block(MoveTarget::After(before[0].clone()), "same")
        .expect("insert a same-text sibling")
        .into_value();

    let after = selectors(&mut graph, 3);
    assert_eq!(after[0], before[0]);
    assert_eq!(after[1], inserted);
    assert!(!before.contains(&after[1]));
    assert_eq!(after[2], before[1]);
}

#[test]
fn deleting_the_first_identical_sibling_keeps_the_survivors_own_id() {
    let (_fixture, mut graph) = open("- same\n- same\n");
    let before = selectors(&mut graph, 2);

    graph
        .remove_block(&before[0])
        .expect("remove the first twin");

    assert_eq!(selectors(&mut graph, 1), vec![before[1].clone()]);
}

#[test]
fn an_append_after_an_unindexed_subtree_reorder_uses_external_alignment() {
    let (fixture, mut graph) = open("- Work\n  - TODO review\n- Home\n  - TODO review\n");
    let before = selectors(&mut graph, 4);
    fixture.write(
        "pages/alpha.md",
        "- Home\n  - TODO review\n- Work\n  - TODO review\n",
    );

    graph
        .append_block("alpha", "note")
        .expect("append after an external reorder");

    let after = selectors(&mut graph, 5);
    assert_eq!(
        &after[..4],
        &[
            before[2].clone(),
            before[3].clone(),
            before[0].clone(),
            before[1].clone(),
        ]
    );
    assert!(!before.contains(&after[4]));
}

#[test]
fn an_append_after_an_unindexed_insert_does_not_reject_the_stale_lineage() {
    let (fixture, mut graph) = open("- first\n- tail\n");
    let before = selectors(&mut graph, 2);
    fixture.write("pages/alpha.md", "- inserted\n- first\n- tail\n");

    graph
        .append_block("alpha", "note")
        .expect("append after an external insertion");

    let after = selectors(&mut graph, 4);
    assert_eq!(&after[1..3], &before);
    assert!(!before.contains(&after[0]));
    assert!(!before.contains(&after[3]));
}
