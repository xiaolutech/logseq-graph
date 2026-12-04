//! Ephemeral id alignment across a re-projection: which held ids survive an edit, and which must
//! expire (ADR-0019).
//!
//! Every test writes a page's Markdown, opens the graph, reads each block's ephemeral id, replaces
//! the page's text the way another program would, and scans the page again. The two rules it pins
//! are:
//!
//! - SAFETY: an id that survives a re-projection names the block it was minted for. It never lands
//!   on a block whose own text changed, and never on a same-text twin the page cannot tell apart
//!   from the original.
//! - LIVENESS: an id survives when the page can tell which block it names — the block's own text is
//!   unchanged and its place in the tree still implies it.
//!
//! The rules conflict exactly where content repeats, so most cases below are a duplicate whose
//! ambiguity the structure around it does, or does not, resolve. Both sides of the conflict matter:
//! an id that expires costs the caller one read, while an id that aliases makes it write a block it
//! never named and leaves no later check able to notice (ADR-0009, ADR-0012, ADR-0019).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use logseq_graph::domain::EphemeralId;
use logseq_graph::engine::{Freshness, Graph};

mod support;

use support::TempGraph;

/// One block as a read of its page answers it.
///
/// The own text and the two identity columns are what the contract talks about: an id may survive a
/// re-projection only on a block whose own text did not change, and only a block that states no
/// `id::` carries an ephemeral id at all (ADR-0012).
struct ReadBlock {
    text: String,
    durable: Option<String>,
    ephemeral: Option<EphemeralId>,
}

/// Every block of `page`, in preorder order.
fn read_page(graph: &mut Graph, page: &str) -> Vec<ReadBlock> {
    let read = graph.page_blocks(page).expect("read the page's blocks");
    read.present()
        .expect("the page is projected")
        .iter()
        .map(|block| ReadBlock {
            text: block.text().to_owned(),
            durable: block.durable_id().map(|id| id.as_str().to_owned()),
            ephemeral: block.ephemeral_id().cloned(),
        })
        .collect()
}

/// Every ephemeral id the page's blocks carry.
fn ids(blocks: &[ReadBlock]) -> HashSet<EphemeralId> {
    blocks
        .iter()
        .filter_map(|block| block.ephemeral.clone())
        .collect()
}

/// The ephemeral id of the block at `preorder` in a read of the page.
fn id_at(blocks: &[ReadBlock], preorder: usize) -> EphemeralId {
    blocks
        .get(preorder)
        .unwrap_or_else(|| panic!("the page has no block at preorder {preorder}"))
        .ephemeral
        .clone()
        .unwrap_or_else(|| panic!("the block at preorder {preorder} carries no ephemeral id"))
}

/// The ephemeral id of the one block whose own text is `text`.
fn id_of(blocks: &[ReadBlock], text: &str) -> EphemeralId {
    let mut matches = blocks.iter().filter(|block| block.text == text);
    let block = matches
        .next()
        .unwrap_or_else(|| panic!("no block states the text {text:?}"));
    assert!(
        matches.next().is_none(),
        "the text {text:?} names more than one block, so it cannot address one of them"
    );
    block
        .ephemeral
        .clone()
        .unwrap_or_else(|| panic!("the block stating {text:?} carries no ephemeral id"))
}

/// Replace a page's text the way another program would, and make the next scan notice.
///
/// The change detector compares `(size, modified)`, and a rewrite of the same length can land on the
/// same timestamp, so the modification time is moved forward. The step is process-wide monotonic,
/// which keeps two rewrites in one test from colliding as well.
fn rewrite(graph: &TempGraph, relative: &str, text: &str) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    graph.write(relative, text);
    let step = NEXT.fetch_add(1, Ordering::Relaxed) + 1;
    graph.set_modified(relative, SystemTime::now() + Duration::from_secs(60 * step));
}

/// Scan the graph again and answer the page as the new projection has it.
fn reproject(graph: &mut Graph, page: &str) -> Vec<ReadBlock> {
    let scanned = graph
        .reads(Freshness::CheckNow)
        .page_blocks(page)
        .expect("scan the page after the edit");
    assert!(
        scanned.present().is_some(),
        "the page is still projected after the edit"
    );
    read_page(graph, page)
}

/// Assert that every id that survived still names a block whose own text is what it was.
///
/// This is the half of safety any surviving id can be held to from the page alone. The other half —
/// that the block is the one the id was minted for rather than a same-text twin — needs the ids the
/// individual test captured, because content alone cannot express it.
fn assert_surviving_ids_kept_their_text(before: &[ReadBlock], after: &[ReadBlock]) {
    let texts: HashMap<EphemeralId, String> = before
        .iter()
        .filter_map(|block| block.ephemeral.clone().map(|id| (id, block.text.clone())))
        .collect();
    for block in after {
        let Some(id) = block.ephemeral.as_ref() else {
            continue;
        };
        let Some(text) = texts.get(id) else {
            continue;
        };
        assert_eq!(
            text,
            &block.text,
            "the id {} survived onto a block whose own text changed: {text:?} became {:?}",
            id.as_str(),
            block.text
        );
    }
}

/// SAFETY and LIVENESS: deleting one of two same-text tasks under different parents.
///
/// The two tasks read identically, which is why a page-wide content match cannot tell them apart,
/// but each sits under a different parent: after the deletion the Home task is the only one left and
/// the subtree around it did not change, so the id it already had still names it. The deleted block's
/// id must name nothing — otherwise a caller holding the Work task's id would edit Home's task.
#[test]
fn deleting_one_of_two_same_text_tasks_under_different_parents_keeps_the_survivor() {
    let graph = TempGraph::new("ephemeral-alignment-delete-under-parent");
    graph.write(
        "pages/todos.md",
        "- Work\n  - TODO buy coffee\n- Home\n  - TODO buy coffee\n",
    );
    let mut opened = graph.open();

    let before = read_page(&mut opened, "todos");
    assert_eq!(before.len(), 4, "two parents, one task under each");
    let work_task = id_at(&before, 1);
    let home_task = id_at(&before, 3);

    rewrite(&graph, "pages/todos.md", "- Home\n  - TODO buy coffee\n");
    let after = reproject(&mut opened, "todos");

    let survivor = id_of(&after, "TODO buy coffee");
    assert_ne!(
        survivor, work_task,
        "the deleted task's id must not be handed to the task that survived"
    );
    assert_eq!(
        survivor, home_task,
        "Home's task is the same block, so the id read before the edit still names it"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// SAFETY: rewriting the first of two identical siblings.
///
/// The edited block states new text, so it is a different block and no block may carry its old id
/// afterwards. The sibling still reads `TODO sync`, but nothing distinguishes it from the twin that
/// changed: handing the edited block's id to it would let a caller edit the block it never named.
/// What the page can still be held to is that whichever ids remain name blocks of unchanged text.
#[test]
fn rewriting_one_of_two_identical_siblings_hands_no_old_id_to_the_survivor() {
    let graph = TempGraph::new("ephemeral-alignment-rewrite-first-twin");
    graph.write("pages/sync.md", "- TODO sync\n- TODO sync\n");
    let mut opened = graph.open();

    let before = read_page(&mut opened, "sync");
    assert_eq!(before.len(), 2, "two identical siblings");
    let rewritten = id_at(&before, 0);

    rewrite(
        &graph,
        "pages/sync.md",
        "- TODO sync, rewritten\n- TODO sync\n",
    );
    let after = reproject(&mut opened, "sync");

    assert_eq!(after.len(), 2);
    let survivor = id_of(&after, "TODO sync");
    assert_ne!(
        survivor, rewritten,
        "the rewritten block's old id must name nothing after the edit"
    );
    assert!(
        !ids(&after).contains(&rewritten),
        "no surviving block may collect the rewritten block's id"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// SAFETY: inserting a third identical sibling above a pair.
///
/// All three blocks read the same on the new page, and all three read the same on the old one, so no
/// old id can be shown to name the block it was minted for: every reuse would be a guess that pairs
/// an id with one of the other twins. What is asserted is therefore the strongest statement the
/// change supports — the two sets of ids are disjoint, so no held id comes back naming a block whose
/// identity the edit made unknowable — plus the general rule that a surviving id never names
/// different text.
#[test]
fn inserting_a_third_identical_sibling_above_two_twins_reuses_no_id() {
    let graph = TempGraph::new("ephemeral-alignment-insert-third-twin");
    graph.write("pages/sync.md", "- TODO sync\n- TODO sync\n");
    let mut opened = graph.open();

    let before = read_page(&mut opened, "sync");
    assert_eq!(before.len(), 2);
    let before_ids = ids(&before);

    rewrite(
        &graph,
        "pages/sync.md",
        "- TODO sync\n- TODO sync\n- TODO sync\n",
    );
    let after = reproject(&mut opened, "sync");

    assert_eq!(after.len(), 3, "the third sibling was inserted");
    assert!(
        ids(&after).is_disjoint(&before_ids),
        "the insert shifted every twin's position, so every old id became a guess: none may \
         survive. Intersection was {:?}",
        ids(&after)
            .intersection(&before_ids)
            .map(EphemeralId::as_str)
            .collect::<Vec<_>>()
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// SAFETY and LIVENESS: deleting one of two same-text parents that carry different children.
///
/// The survivor states the same own text as the deleted parent, so a match by text would hand it the
/// deleted parent's id — or the deleted child's — and a caller cleaning up under `secret a` would
/// edit `secret b`. The surviving subtree is the one the edit did not touch, so it keeps its own ids.
#[test]
fn deleting_a_parent_that_has_a_same_text_twin_keeps_the_survivors_own_ids() {
    let graph = TempGraph::new("ephemeral-alignment-delete-twin-parent");
    graph.write(
        "pages/notes.md",
        "- Notes\n  - secret a\n- Notes\n  - secret b\n",
    );
    let mut opened = graph.open();

    let before = read_page(&mut opened, "notes");
    assert_eq!(before.len(), 4, "two parents, one child under each");
    let deleted_parent = id_at(&before, 0);
    let deleted_child = id_at(&before, 1);
    let survivor_parent = id_at(&before, 2);
    let survivor_child = id_at(&before, 3);

    rewrite(&graph, "pages/notes.md", "- Notes\n  - secret b\n");
    let after = reproject(&mut opened, "notes");

    let notes = id_of(&after, "Notes");
    assert_ne!(
        notes, deleted_parent,
        "the deleted parent's id must name nothing now"
    );
    assert_ne!(
        notes, deleted_child,
        "the deleted child's id must not name a parent"
    );
    assert_eq!(
        notes, survivor_parent,
        "the surviving subtree is untouched, so its parent keeps the id it had"
    );
    assert_eq!(
        id_of(&after, "secret b"),
        survivor_child,
        "the child of the untouched subtree keeps its own id"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// LIVENESS: reordering unique siblings.
///
/// Each subtree reads uniquely on both sides, so the structure says which block is which even though
/// every preorder position moved: all three ids survive and follow their blocks.
#[test]
fn reordering_unique_siblings_keeps_every_id() {
    let graph = TempGraph::new("ephemeral-alignment-reorder");
    graph.write("pages/ordered.md", "- first\n- second\n- third\n");
    let mut opened = graph.open();

    let before = read_page(&mut opened, "ordered");
    assert_eq!(before.len(), 3);
    let before_ids = ids(&before);

    rewrite(&graph, "pages/ordered.md", "- third\n- first\n- second\n");
    let after = reproject(&mut opened, "ordered");

    assert_eq!(
        ids(&after),
        before_ids,
        "every block of the page is unique, so every id survives the reorder"
    );
    assert_eq!(id_at(&after, 0), id_of(&before, "third"));
    assert_eq!(id_at(&after, 1), id_of(&before, "first"));
    assert_eq!(id_at(&after, 2), id_of(&before, "second"));
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// LIVENESS: two same-text tasks under different parents survive an edit elsewhere on the page.
///
/// This is the case a page-wide uniqueness rule cannot give: the duplicates' text repeats, so that
/// rule expires both ids. The tree says otherwise — each task sits inside its own unchanged subtree —
/// so both keep the ids they had and only the edited block mints.
#[test]
fn editing_an_unrelated_block_keeps_both_duplicates_under_different_parents() {
    let graph = TempGraph::new("ephemeral-alignment-duplicates-unrelated-edit");
    graph.write(
        "pages/todos.md",
        "- Work\n  - TODO buy coffee\n- Home\n  - TODO buy coffee\n- Notes\n  - remember the milk\n",
    );
    let mut opened = graph.open();

    let before = read_page(&mut opened, "todos");
    assert_eq!(before.len(), 6);
    let work_task = id_at(&before, 1);
    let home_task = id_at(&before, 3);
    let notes_item = id_at(&before, 5);

    rewrite(
        &graph,
        "pages/todos.md",
        "- Work\n  - TODO buy coffee\n- Home\n  - TODO buy coffee\n- Notes\n  - remember the milk, edited\n",
    );
    let after = reproject(&mut opened, "todos");

    assert_eq!(after.len(), 6);
    assert_eq!(after[1].text, "TODO buy coffee");
    assert_eq!(after[3].text, "TODO buy coffee");
    assert_eq!(
        id_at(&after, 1),
        work_task,
        "Work's task keeps its id: an edit elsewhere on the page is no evidence against it"
    );
    assert_eq!(
        id_at(&after, 3),
        home_task,
        "Home's task keeps its id for the same reason, which a page-global rule would expire"
    );
    assert_ne!(
        id_at(&after, 5),
        notes_item,
        "only the edited block is a different block, so only its id expires"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// LIVENESS: an unchanged run of identical siblings between two unique anchors.
///
/// The two `TODO sync` blocks read identically on both sides, so their own text proves nothing; what
/// proves it is the frame around them. The anchors keep their own text, so they are unique on both
/// sides, and the run between them reads the same key for key — enough evidence to pair it position
/// by position. The blocks edited are outside the run (each anchor's own child), which is what an
/// edit elsewhere must cost the run: nothing.
#[test]
fn editing_blocks_outside_an_identical_run_keeps_the_runs_ids() {
    let graph = TempGraph::new("ephemeral-alignment-run-between-anchors");
    graph.write(
        "pages/run.md",
        "- Sprint\n  - status old\n- TODO sync\n- TODO sync\n- Archive\n  - state old\n",
    );
    let mut opened = graph.open();

    let before = read_page(&mut opened, "run");
    assert_eq!(before.len(), 6);
    let sprint = id_at(&before, 0);
    let status = id_at(&before, 1);
    let first_run = id_at(&before, 2);
    let second_run = id_at(&before, 3);
    let archive = id_at(&before, 4);
    let state = id_at(&before, 5);

    rewrite(
        &graph,
        "pages/run.md",
        "- Sprint\n  - status new\n- TODO sync\n- TODO sync\n- Archive\n  - state new\n",
    );
    let after = reproject(&mut opened, "run");

    assert_eq!(after.len(), 6);
    assert_eq!(after[2].text, "TODO sync");
    assert_eq!(after[3].text, "TODO sync");
    // The scan did run: the two edited blocks state new text, so their own ids are gone. That is
    // what makes the run's survival below an answer about alignment rather than a page nobody
    // re-projected.
    assert_ne!(
        id_at(&after, 1),
        status,
        "the edited child of the first anchor is a different block"
    );
    assert_ne!(
        id_at(&after, 5),
        state,
        "the edited child of the second anchor is a different block"
    );
    assert_eq!(id_at(&after, 0), sprint, "the first anchor keeps its id");
    assert_eq!(id_at(&after, 4), archive, "the second anchor keeps its id");
    assert_eq!(
        id_at(&after, 2),
        first_run,
        "the run is unchanged and the anchors still bound it, so its first sibling keeps its id"
    );
    assert_eq!(
        id_at(&after, 3),
        second_run,
        "the second sibling of the run keeps its id for the same reason"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// LIVENESS: moving a block that has children.
///
/// The moved subtree reads identically on both sides and occurs once, so nothing else on the page
/// could be it. The block and its child keep their ids at the new position.
#[test]
fn moving_a_block_with_children_keeps_the_ids_of_the_block_and_its_child() {
    let graph = TempGraph::new("ephemeral-alignment-move-subtree");
    graph.write("pages/move.md", "- a\n  - a1\n- b\n");
    let mut opened = graph.open();

    let before = read_page(&mut opened, "move");
    assert_eq!(before.len(), 3);
    let a = id_at(&before, 0);
    let a1 = id_at(&before, 1);
    let b = id_at(&before, 2);

    rewrite(&graph, "pages/move.md", "- b\n- a\n  - a1\n");
    let after = reproject(&mut opened, "move");

    assert_eq!(after.len(), 3);
    assert_eq!(id_at(&after, 0), b);
    assert_eq!(
        id_at(&after, 1),
        a,
        "the moved block keeps its id: its own bytes are the evidence, not its position"
    );
    assert_eq!(
        id_at(&after, 2),
        a1,
        "a child moves with its parent and keeps its id as well"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// LIVENESS: a block that states an `id::` across an edit of its own text.
///
/// The file states the block's identity, so a re-projection may not overrule it: the edited block
/// keeps the durable id it states, and its children — whose own text did not change — keep their
/// ephemeral ids.
#[test]
fn a_block_that_states_an_id_keeps_it_while_its_children_keep_theirs() {
    const ID: &str = "01234567-89ab-cdef-0123-456789abcdef";
    let graph = TempGraph::new("ephemeral-alignment-durable-anchor");
    graph.write(
        "pages/identified.md",
        "- identified\n  id:: 01234567-89ab-cdef-0123-456789abcdef\n  - child one\n  - child two\n",
    );
    let mut opened = graph.open();

    let before = read_page(&mut opened, "identified");
    assert_eq!(before.len(), 3);
    assert_eq!(before[0].durable.as_deref(), Some(ID));
    assert_eq!(
        before[0].ephemeral, None,
        "an identified block has no ephemeral id (ADR-0012)"
    );
    let child_one = id_at(&before, 1);
    let child_two = id_at(&before, 2);

    rewrite(
        &graph,
        "pages/identified.md",
        "- identified, edited\n  id:: 01234567-89ab-cdef-0123-456789abcdef\n  - child one\n  - child two\n",
    );
    let after = reproject(&mut opened, "identified");

    assert_eq!(after.len(), 3);
    assert!(
        after[0].text.contains("identified, edited"),
        "the scan projected the edited text, not the bytes from before the edit: {:?}",
        after[0].text
    );
    assert_eq!(
        after[0].durable.as_deref(),
        Some(ID),
        "an edit of the text does not change the id the file states"
    );
    assert_eq!(after[0].ephemeral, None);
    assert_eq!(
        id_at(&after, 1),
        child_one,
        "the child's own text did not change, so it keeps its ephemeral id"
    );
    assert_eq!(
        id_at(&after, 2),
        child_two,
        "the second child keeps its id too"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// SAFETY: two subtrees that read alike but state different `id::` values are not one subtree.
///
/// The twins' own text is the same at every level, so nothing in the text says which is which. The
/// `id::` inside each one does, and a subtree anchored as a whole has to carry it: without it the
/// walk pairs the twins by position and hands each one the other's children, which lands a held id on
/// a block with different `id::` descendants.
#[test]
fn twins_that_differ_only_by_a_stated_id_keep_their_own_ids_when_they_swap() {
    let graph = TempGraph::new("ephemeral-alignment-durable-twin");
    let first = "11111111-1111-4111-8111-111111111111";
    let second = "22222222-2222-4222-8222-222222222222";
    graph.write(
        "pages/Studio.md",
        format!(
            "- N\n  - c\n    - kid\n      id:: {first}\n  - c\n    - kid\n      id:: {second}\n"
        ),
    );
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");
    assert_eq!(before.len(), 5);

    rewrite(
        &graph,
        "pages/Studio.md",
        &format!(
            "- N\n  - c\n    - kid\n      id:: {second}\n  - c\n    - kid\n      id:: {first}\n"
        ),
    );
    let after = reproject(&mut opened, "Studio");

    assert_eq!(
        after[2].durable.as_deref(),
        Some(second),
        "the first `c` now carries the second twin's child"
    );
    assert_eq!(
        id_at(&after, 3),
        id_at(&before, 1),
        "the `c` that carries {first} kept the id it had"
    );
    assert_eq!(
        id_at(&after, 1),
        id_at(&before, 3),
        "the `c` that carries {second} kept the id it had"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// SAFETY: a parent does not keep its id when its matched children changed place.
///
/// Both `a` blocks read the same and sit under parents that read the same, so text alone cannot
/// separate them. Their children already carry the answer: `p1` and `p2` are matched by their own
/// subtrees, and the fresh `a` holds `p2` where the stored `a` held `p1`. Keeping the id would let a
/// caller that read the first `a` write into the second one's subtree.
#[test]
fn a_parent_whose_matched_child_changed_place_mints() {
    let graph = TempGraph::new("ephemeral-alignment-parent-evidence");
    graph.write("pages/Studio.md", "- P\n  - a\n    - p1\n- Q\n  - p2\n");
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");
    assert_eq!(before.len(), 5);

    rewrite(
        &graph,
        "pages/Studio.md",
        "- P\n  - a\n    - p2\n- Q\n  - p1\n",
    );
    let after = reproject(&mut opened, "Studio");

    assert_ne!(
        id_at(&after, 1),
        id_at(&before, 1),
        "the `a` under P now holds Q's child, so it is not the block that was read"
    );
    assert_eq!(
        id_of(&after, "p1"),
        id_of(&before, "p1"),
        "a leaf that only moved keeps its id"
    );
    assert_eq!(
        id_of(&after, "p2"),
        id_of(&before, "p2"),
        "a leaf that only moved keeps its id"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// SAFETY: two same-text headings of different levels that swap places.
///
/// `## Notes` then `# Notes` is also what exchanging the two levels in place produces, so the file
/// cannot say which block is which. Neither id may land on the other heading; both may expire.
#[test]
fn swapped_headings_of_different_levels_hand_no_id_across() {
    let graph = TempGraph::new("ephemeral-alignment-heading-levels");
    graph.write("pages/Studio.md", "# Notes\n## Notes\n");
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");
    assert_eq!(before.len(), 2);

    rewrite(&graph, "pages/Studio.md", "## Notes\n# Notes\n");
    let after = reproject(&mut opened, "Studio");

    assert!(
        ids(&before).is_disjoint(&ids(&after)),
        "a move and a level exchange read the same, so no heading id survives"
    );
}

/// SAFETY: two same-text headings that exchange levels without moving.
#[test]
fn exchanging_same_text_heading_levels_in_place_hands_no_id_across() {
    let graph = TempGraph::new("ephemeral-alignment-heading-exchange");
    graph.write("pages/Studio.md", "# Notes\n## Notes\n- other\n");
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");

    rewrite(&graph, "pages/Studio.md", "## Notes\n# Notes\n- other\n");
    let after = reproject(&mut opened, "Studio");

    assert_ne!(id_at(&after, 0), id_at(&before, 1));
    assert_ne!(id_at(&after, 1), id_at(&before, 0));
    assert_eq!(id_of(&after, "other"), id_of(&before, "other"));
}

/// SAFETY: a relevelled heading that moved is no boundary for twins whose sides changed.
///
/// `- a`, `# Plan`, `- a` → `- a`, `## Plan` is the first `a` kept or the second moved up while the
/// first was deleted; the survivor must not inherit the first one's id on the strength of position.
#[test]
fn a_moved_relevelled_heading_hands_no_twin_id_across() {
    let graph = TempGraph::new("ephemeral-alignment-relevel-boundary");
    graph.write("pages/Studio.md", "- a\n# Plan\n- a\n");
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");
    assert_eq!(before.len(), 3);

    rewrite(&graph, "pages/Studio.md", "- a\n## Plan\n");
    let after = reproject(&mut opened, "Studio");

    assert_ne!(id_at(&after, 0), id_at(&before, 0));
    assert_ne!(id_at(&after, 0), id_at(&before, 2));
    assert_eq!(id_of(&after, "Plan"), id_of(&before, "Plan"));
}

/// SAFETY and LIVENESS: an unrelated demotion leaves swapped same-text subtrees their own ids.
#[test]
fn an_unrelated_demotion_leaves_swapped_subtrees_their_own_ids() {
    let graph = TempGraph::new("ephemeral-alignment-unrelated-demotion");
    graph.write(
        "pages/Studio.md",
        "- Notes\n  - Alpha\n- Notes\n  - Beta\n- Reference\n  - Alpha\n  - Beta\n# Plan\n",
    );
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");
    assert_eq!(before.len(), 8);

    rewrite(
        &graph,
        "pages/Studio.md",
        "- Notes\n  - Beta\n- Notes\n  - Alpha\n- Reference\n  - Alpha\n  - Beta\n## Plan\n",
    );
    let after = reproject(&mut opened, "Studio");

    assert_eq!(
        id_at(&after, 2),
        id_at(&before, 0),
        "Notes(Alpha) follows Alpha"
    );
    assert_eq!(
        id_at(&after, 0),
        id_at(&before, 2),
        "Notes(Beta) follows Beta"
    );
    assert_eq!(id_of(&after, "Plan"), id_of(&before, "Plan"));
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// LIVENESS: inserting the first heading beside an unchanged bullet leaves the bullet its id.
#[test]
fn inserting_a_first_heading_leaves_an_unchanged_sibling_its_id() {
    let graph = TempGraph::new("ephemeral-alignment-first-heading");
    graph.write(
        "pages/Studio.md",
        "- Group A\n  - Topic\n- Group B\n  - Topic\n",
    );
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");
    let topic = id_at(&before, 1);

    rewrite(
        &graph,
        "pages/Studio.md",
        "- Group A\n  # Plan\n  - Topic\n- Group B\n  - Topic\n",
    );
    let after = reproject(&mut opened, "Studio");

    assert_eq!(after[2].text, "Topic");
    assert_eq!(id_at(&after, 2), topic);
    assert_eq!(id_at(&after, 4), id_at(&before, 3));
}

/// SAFETY: deleting one of two same-text headings hands its id to neither survivor.
///
/// Removing the `# Notes` line hands `Task` to `## Notes`, and the result reads the same as deleting
/// `## Notes` and promoting nothing; the deleted heading's id must find no block.
#[test]
fn deleting_one_of_two_same_text_headings_hands_its_id_to_neither() {
    let graph = TempGraph::new("ephemeral-alignment-heading-delete");
    graph.write("pages/Studio.md", "## Notes\n# Notes\n  - Task\n");
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");
    assert_eq!(before.len(), 3);

    rewrite(&graph, "pages/Studio.md", "## Notes\n  - Task\n");
    let after = reproject(&mut opened, "Studio");

    assert_eq!(after.len(), 2);
    assert_ne!(
        id_at(&after, 0),
        id_at(&before, 1),
        "the deleted heading's id names no block"
    );
    assert!(!ids(&after).contains(&id_at(&before, 1)));
    assert_eq!(id_of(&after, "Task"), id_of(&before, "Task"));
}

/// LIVENESS: a heading whose level alone changed is still the block that was read.
#[test]
fn a_heading_whose_level_changed_keeps_its_id_when_its_text_is_unique() {
    let graph = TempGraph::new("ephemeral-alignment-heading-relevel");
    graph.write("pages/Studio.md", "# Notes\n- other\n");
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");

    rewrite(&graph, "pages/Studio.md", "## Notes\n- other\n");
    let after = reproject(&mut opened, "Studio");

    assert_eq!(id_at(&after, 0), id_at(&before, 0));
    assert_eq!(id_of(&after, "other"), id_of(&before, "other"));
}

/// SAFETY: a child moved to an empty same-text parent does not carry its old parent's id along.
///
/// The two `Notes` read the same, so only the children say which is which, and the child that moved
/// says either could be the one that moved. The source's id must name the source or nothing.
#[test]
fn a_child_moved_between_same_text_parents_hands_no_parent_id_across() {
    let graph = TempGraph::new("ephemeral-alignment-moved-child");
    graph.write(
        "pages/Studio.md",
        "- Notes\n- Notes\n  - Task\n  - Template\n  - Template\n",
    );
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");
    assert_eq!(before.len(), 5);

    rewrite(
        &graph,
        "pages/Studio.md",
        "- Notes\n  - Task\n- Notes\n  - Template\n  - Template\n",
    );
    let after = reproject(&mut opened, "Studio");

    let source = id_at(&before, 1);
    assert_ne!(
        id_at(&after, 0),
        source,
        "the source parent's id must not name the parent the child moved to"
    );
    let empty = id_at(&before, 0);
    assert_ne!(
        id_at(&after, 2),
        empty,
        "the empty parent's id must not name the source"
    );
    assert_eq!(
        id_of(&after, "Task"),
        id_of(&before, "Task"),
        "the moved child keeps its id"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// LIVENESS: children that swap places under one parent leave the parent its id.
#[test]
fn reordering_children_keeps_their_parents_id() {
    let graph = TempGraph::new("ephemeral-alignment-child-reorder");
    graph.write("pages/Studio.md", "- Plan\n  - First\n  - Second\n");
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");

    rewrite(&graph, "pages/Studio.md", "- Plan\n  - Second\n  - First\n");
    let after = reproject(&mut opened, "Studio");

    assert_eq!(id_of(&after, "Plan"), id_of(&before, "Plan"));
    assert_eq!(id_of(&after, "First"), id_of(&before, "First"));
    assert_eq!(id_of(&after, "Second"), id_of(&before, "Second"));
}

/// SAFETY: demoting two same-text headings in place hands neither one the other's id.
///
/// The pair reads `Notes` at two levels, and after the edit it still reads `Notes` at two levels —
/// one level lower. The old level-2 heading and the new level-2 heading are the same reading at
/// different positions, and under a whole-list demotion either block could be the one that stayed
/// level 2. Pairing them by level would hand the second heading's id to the first.
#[test]
fn demoting_same_text_headings_in_place_hands_no_heading_id_across() {
    let graph = TempGraph::new("ephemeral-alignment-demote-headings");
    graph.write("pages/Studio.md", "# Notes\n## Notes\n");
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");
    assert_eq!(before.len(), 2);

    rewrite(&graph, "pages/Studio.md", "## Notes\n### Notes\n");
    let after = reproject(&mut opened, "Studio");

    assert_ne!(
        after[0].ephemeral, before[1].ephemeral,
        "the second heading's id must not come to name the first"
    );
    assert_ne!(
        after[1].ephemeral, before[0].ephemeral,
        "the first heading's id must not come to name the second"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}

/// LIVENESS: a heading's level change does not expire the identical bullets beside it.
///
/// The heading states unique text, so it is the only block that text can name and it keeps its id.
/// The two bullets below it read alike and none of them changed, so they keep theirs as well: a
/// level change is a change to one block's own reading, not to its neighbours'.
#[test]
fn changing_a_headings_level_leaves_its_sibling_bullets_alone() {
    let graph = TempGraph::new("ephemeral-alignment-heading-level-bullets");
    graph.write("pages/Studio.md", "# Plan\n- a\n- a\n");
    let mut opened = graph.open();
    let before = read_page(&mut opened, "Studio");
    assert_eq!(before.len(), 3);
    let (heading, first_bullet, second_bullet) =
        (id_at(&before, 0), id_at(&before, 1), id_at(&before, 2));

    rewrite(&graph, "pages/Studio.md", "## Plan\n- a\n- a\n");
    let after = reproject(&mut opened, "Studio");

    assert_eq!(id_at(&after, 0), heading, "the heading kept its id");
    assert_eq!(
        id_at(&after, 1),
        first_bullet,
        "the first bullet kept its id"
    );
    assert_eq!(
        id_at(&after, 2),
        second_bullet,
        "the second bullet kept its id"
    );
    assert_surviving_ids_kept_their_text(&before, &after);
}
