use crate::index::test_support::*;
use crate::index::Index;

#[test]
fn a_blocks_task_facts_are_stored_from_the_same_text_as_the_rest_of_the_row() {
    let mut index = Index::open_in_memory().expect("open index");
    project(
        &mut index,
        "tasks",
        "- TODO [#A] buy milk\n- plain\n- DONE finished\n- [#C] no marker\n- TODO buy [#B] milk\n",
    )
    .expect("replace page");

    // The two columns read the text of the same parse that filled `blocks.text`: a marker word
    // is stored as the marker, a `[#A]`-shaped group only when it sits where a priority belongs,
    // and a block that states neither stores NULL rather than a word. A `[#B]` in the
    // description is description.
    assert_eq!(
        fact_rows(&index, TASK_FACTS, "tasks"),
        ["0|TODO|A", "1|-|-", "2|DONE|-", "3|-|C", "4|TODO|-"]
    );
}

#[test]
fn replacing_a_page_with_identical_bytes_reuses_every_id() {
    let mut index = Index::open_in_memory().expect("open index");
    const BEFORE: &str = "- TODO [#A] buy milk\n- DOING [#C] write it\n";
    const AFTER: &str = "- DONE [#B] buy milk\n- plain\n";
    let stored_ids = |index: &Index| -> Vec<String> {
        all_rows(
            index,
            "SELECT blocks.ephemeral_id
               FROM blocks
               JOIN pages ON pages.id = blocks.page_id
              WHERE pages.name = 'tasks'
              ORDER BY blocks.preorder",
        )
    };

    project(&mut index, "tasks", BEFORE).expect("first projection");
    let first_ids = stored_ids(&index);
    assert_eq!(
        fact_rows(&index, TASK_FACTS, "tasks"),
        ["0|TODO|A", "1|DOING|C"]
    );

    // The same bytes are the same blocks, so the ephemeral ids are reused and the task facts
    // are written again unchanged: a re-projection that changes nothing expires no selector.
    project(&mut index, "tasks", BEFORE).expect("second projection");
    assert_eq!(stored_ids(&index), first_ids);
    assert_eq!(
        fact_rows(&index, TASK_FACTS, "tasks"),
        ["0|TODO|A", "1|DOING|C"]
    );

    // Every block's text changed here, so every block mints: the facts and the identity follow the
    // new text, and an id never names a block whose content differs. A page where only one block
    // changed keeps the other ids — that is `an_edit_replaces_only_the_id_of_the_block_it_changed`.
    project(&mut index, "tasks", AFTER).expect("third projection");
    let replaced_ids = stored_ids(&index);
    assert!(
        replaced_ids.iter().all(|id| !first_ids.contains(id)),
        "a changed page mints new ephemeral ids: {replaced_ids:?}"
    );
    assert_eq!(
        fact_rows(&index, TASK_FACTS, "tasks"),
        ["0|DONE|B", "1|-|-"]
    );
}

/// Text → ephemeral id, for the blocks of one page, in document order.
fn ids_by_text(index: &Index, name: &str) -> Vec<(String, Option<String>)> {
    all_rows(
        index,
        &format!(
            "SELECT blocks.text || '|' || COALESCE(blocks.ephemeral_id, '-')
               FROM blocks
               JOIN pages ON pages.id = blocks.page_id
              WHERE pages.name = '{name}'
              ORDER BY blocks.preorder"
        ),
    )
    .into_iter()
    .map(|row| {
        let (text, id) = row.rsplit_once('|').expect("text|id");
        (text.to_owned(), Some(id.to_owned()))
    })
    .collect()
}

fn id_of(rows: &[(String, Option<String>)], text: &str) -> String {
    rows.iter()
        .find(|(block, _)| block == text)
        .and_then(|(_, id)| id.clone())
        .unwrap_or_else(|| panic!("no block {text:?} in {rows:?}"))
}

#[test]
fn an_edit_replaces_only_the_id_of_the_block_it_changed() {
    let mut index = Index::open_in_memory().expect("open index");
    project(&mut index, "notes", "- one\n- two\n- three\n").expect("first");
    let before = ids_by_text(&index, "notes");

    project(&mut index, "notes", "- one\n- two edited\n- three\n").expect("second");
    let after = ids_by_text(&index, "notes");

    // The edited block is a different block; its neighbours are not.
    assert_eq!(id_of(&after, "one"), id_of(&before, "one"));
    assert_eq!(id_of(&after, "three"), id_of(&before, "three"));
    assert_ne!(id_of(&after, "two edited"), id_of(&before, "two"));
}

#[test]
fn an_insert_above_keeps_the_ids_of_the_blocks_it_pushed_down() {
    let mut index = Index::open_in_memory().expect("open index");
    project(&mut index, "notes", "- alpha\n  - child\n- beta\n").expect("first");
    let before = ids_by_text(&index, "notes");

    project(
        &mut index,
        "notes",
        "- inserted\n- alpha\n  - child\n- beta\n",
    )
    .expect("second");
    let after = ids_by_text(&index, "notes");

    // Every block below the insert sits at a new preorder and keeps the identity it had: an id
    // names a block's content, not its row number.
    assert_eq!(id_of(&after, "alpha"), id_of(&before, "alpha"));
    assert_eq!(id_of(&after, "child"), id_of(&before, "child"));
    assert_eq!(id_of(&after, "beta"), id_of(&before, "beta"));
}

#[test]
fn deleting_a_block_leaves_the_ids_of_the_rest_alone() {
    let mut index = Index::open_in_memory().expect("open index");
    project(&mut index, "notes", "- one\n- two\n- three\n").expect("first");
    let before = ids_by_text(&index, "notes");

    project(&mut index, "notes", "- one\n- three\n").expect("second");
    let after = ids_by_text(&index, "notes");

    assert_eq!(id_of(&after, "one"), id_of(&before, "one"));
    assert_eq!(id_of(&after, "three"), id_of(&before, "three"));
}

#[test]
fn a_moved_block_keeps_its_id() {
    let mut index = Index::open_in_memory().expect("open index");
    project(&mut index, "notes", "- first\n- second\n- third\n").expect("first");
    let before = ids_by_text(&index, "notes");

    project(&mut index, "notes", "- third\n- first\n- second\n").expect("second");
    let after = ids_by_text(&index, "notes");

    for text in ["first", "second", "third"] {
        assert_eq!(
            id_of(&after, text),
            id_of(&before, text),
            "{text} kept its identity across the move"
        );
    }
}

#[test]
fn a_deleted_twin_hands_its_id_to_no_survivor() {
    let mut index = Index::open_in_memory().expect("open index");
    project(
        &mut index,
        "notes",
        "- same\n  - doomed child\n- same\n  - kept child\n- unique\n",
    )
    .expect("first");
    let before = ids_by_text(&index, "notes");

    // The first twin and its child are deleted. The twins read the same, so their text cannot say
    // which one went — but their subtrees can: the surviving one still carries `kept child`, which
    // makes its whole subtree the one that stood second, so it keeps that twin's id and the deleted
    // twin's id comes to name nothing.
    project(&mut index, "notes", "- same\n  - kept child\n- unique\n").expect("second");
    let after = ids_by_text(&index, "notes");

    assert_eq!(after[0].0, "same");
    assert_eq!(
        after[0].1, before[2].1,
        "the twin that kept its child kept its id: {before:?} -> {after:?}"
    );
    assert_ne!(
        after[0].1, before[0].1,
        "the deleted twin's id must not come to name the survivor: {before:?} -> {after:?}"
    );
    assert_eq!(id_of(&after, "kept child"), id_of(&before, "kept child"));
    assert_eq!(id_of(&after, "unique"), id_of(&before, "unique"));
}

#[test]
fn twins_that_swap_places_keep_the_ids_their_subtrees_earned() {
    let mut index = Index::open_in_memory().expect("open index");
    project(
        &mut index,
        "notes",
        "- same\n  - x\n- same\n  - y\n- other\n",
    )
    .expect("first");
    let before = ids_by_text(&index, "notes");

    // The twins swap places with their children. Their text is the same, so position would hand the
    // first position's id to whichever twin stands there now; their subtrees differ, though, and a
    // subtree that reads identically and occurs once per side is the same subtree even after a move.
    // Each twin therefore follows its own child, and so does each child.
    project(
        &mut index,
        "notes",
        "- same\n  - y\n- same\n  - x\n- other\n",
    )
    .expect("second");
    let after = ids_by_text(&index, "notes");

    assert_eq!(
        (
            after[0].0.as_str(),
            after[1].0.as_str(),
            after[2].0.as_str()
        ),
        ("same", "y", "same")
    );
    assert_eq!(
        after[0].1, before[2].1,
        "the twin that carries y kept the id it had: {before:?} -> {after:?}"
    );
    assert_eq!(
        after[2].1, before[0].1,
        "the twin that carries x kept the id it had: {before:?} -> {after:?}"
    );
    for text in ["x", "y", "other"] {
        assert_eq!(id_of(&after, text), id_of(&before, text), "{text}");
    }
}

#[test]
fn a_block_that_states_an_id_takes_none_and_keeps_nothing() {
    let mut index = Index::open_in_memory().expect("open index");
    project(
        &mut index,
        "notes",
        "- durable\n  id:: 11111111-1111-4111-8111-111111111111\n",
    )
    .expect("first");

    let rows = ids_by_text(&index, "notes");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].1.as_deref(),
        Some("-"),
        "a durable block has no ephemeral id"
    );
}
