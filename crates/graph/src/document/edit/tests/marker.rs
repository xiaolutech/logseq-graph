//! marker edit tests.

use super::*;

#[test]
fn unfolding_at_eof_restores_the_original_missing_final_newline() {
    for (before, folded) in [
        (
            "- Parent\n  detail",
            "- Parent\n  detail\n  collapsed:: true",
        ),
        (
            "- Parent\r\n  detail",
            "- Parent\r\n  detail\r\n  collapsed:: true",
        ),
    ] {
        let document = parse(before);
        let output = document
            .set_block_collapsed_text(BlockLocator::Indices(&[0]), true)
            .expect("fold")
            .expect("write collapsed");
        assert_eq!(output, folded);
        let unfolded = parse(folded)
            .set_block_collapsed_text(BlockLocator::Indices(&[0]), false)
            .expect("unfold")
            .expect("remove collapsed");
        assert_eq!(unfolded, before);
    }
}

#[test]
fn unfolding_a_marker_property_keeps_the_empty_marker_and_existing_edit_refusal() {
    let document = parse(
        "- collapsed:: true\n  id:: 11111111-1111-1111-1111-111111111111\n  content\n  - Note\n",
    );
    let unfolded = document
        .set_block_collapsed_text(BlockLocator::Indices(&[0]), false)
        .expect("unfold")
        .expect("remove collapsed");
    assert_eq!(
        unfolded,
        "- \n  id:: 11111111-1111-1111-1111-111111111111\n  content\n  - Note\n"
    );
    let after = parse(&unfolded);
    for replacement in ["new content", "# Heading"] {
        assert_eq!(
            after.set_block_text_text(BlockLocator::Id(ID_A), replacement),
            Err(EditError::InterleavedProperties)
        );
    }
    assert_eq!(
        after.split_block_text(BlockLocator::Id(ID_A), 4),
        Ok("- \n  id:: 11111111-1111-1111-1111-111111111111\n  con\n  - Note\n- tent\n".to_owned())
    );
    let with_sibling =
        parse("- \n  id:: 11111111-1111-1111-1111-111111111111\n  content\n  - Note\n- more\n");
    assert_eq!(
        with_sibling.merge_block_text(BlockLocator::Indices(&[1])),
        Ok("- \n  id:: 11111111-1111-1111-1111-111111111111\n  contentmore\n  - Note\n".to_owned())
    );
}

#[test]
fn removing_another_property_after_unfolding_a_marker_property_keeps_the_block() {
    let unfolded = parse("- collapsed:: true\n  keep:: value\n  Parent\n  - Note\n")
        .set_block_collapsed_text(BlockLocator::Indices(&[0]), false)
        .unwrap()
        .unwrap();
    let removed = parse(&unfolded)
        .remove_block_property_text(BlockLocator::Indices(&[0]), "keep")
        .expect("remove the continuation property");
    assert_eq!(removed, "- \n  Parent\n  - Note\n");
}

#[test]
fn unfolding_a_marker_property_keeps_the_id_off_the_marker_and_the_child_in_place() {
    let unfolded = parse(
        "- collapsed:: true\n  id:: 11111111-1111-1111-1111-111111111111\n  Parent\n  - Note\n",
    )
    .set_block_collapsed_text(BlockLocator::Indices(&[0]), false)
    .unwrap()
    .unwrap();
    let edited = parse(&unfolded)
        .update_block_text(BlockLocator::Id(ID_A), "Renamed\ncontinued")
        .expect("update with the child and id in place");
    assert_eq!(
        unfolded,
        "- \n  id:: 11111111-1111-1111-1111-111111111111\n  Parent\n  - Note\n"
    );
    assert_eq!(
        edited,
        "- Renamed\n  continued\n  id:: 11111111-1111-1111-1111-111111111111\n  - Note\n"
    );
}

#[test]
fn a_block_with_a_remaining_property_can_become_a_task_after_unfolding() {
    use crate::domain::{TaskEdit, TaskMarker};

    let unfolded = parse("- collapsed:: true\n  keep:: value\n  Parent\n  - Note\n")
        .set_block_collapsed_text(BlockLocator::Indices(&[0]), false)
        .unwrap()
        .unwrap();
    let task = parse(&unfolded)
        .edit_task_text(
            BlockLocator::Indices(&[0]),
            TaskEdit::SetMarker(TaskMarker::Todo),
        )
        .expect("convert the unfolded block to a task");
    assert_eq!(task, "- TODO \n  keep:: value\n  Parent\n  - Note\n");
}

#[test]
fn unfolding_a_property_on_the_marker_line_keeps_the_block_and_its_children() {
    let source = "- collapsed:: true\n  - Note\n- Next\n";
    let edited = parse(source)
        .set_block_collapsed_text(BlockLocator::Indices(&[0]), false)
        .expect("unfold the block")
        .expect("remove the property");
    assert_eq!(edited, "- \n  - Note\n- Next\n");
    assert_eq!(block_shapes(&parse(source)), block_shapes(&parse(&edited)));
}

#[test]
fn the_first_property_leaves_empty_block_boundary_lines_outside_the_editable_text() {
    let source = "- Parent\n  continued\n\n  - Note\n";
    let edited = parse(source)
        .upsert_block_property_text(BlockLocator::Indices(&[0]), "collapsed", "true")
        .expect("insert the first property");
    assert_eq!(
        edited,
        "- Parent\n  continued\n  collapsed:: true\n\n  - Note\n"
    );
    assert_eq!(
        PageFacts::extract(&parse(&edited)).blocks()[0].editable_text(),
        "Parent\ncontinued"
    );
}

#[test]
fn the_first_property_is_written_outside_a_fence() {
    for (source, expected) in [
        (
            "- TODO x\n  ```\n  code\n",
            "- TODO x\n  collapsed:: true\n  ```\n  code\n",
        ),
        (
            "- TODO x\n  #+BEGIN_SRC\n  code\n",
            "- TODO x\n  collapsed:: true\n  #+BEGIN_SRC\n  code\n",
        ),
        (
            "- TODO x\n  ```\n  code\n  ```\n",
            "- TODO x\n  ```\n  code\n  ```\n  collapsed:: true\n",
        ),
    ] {
        let edited = parse(source)
            .upsert_block_property_text(BlockLocator::Indices(&[0]), "collapsed", "true")
            .expect("write the property outside the opaque region");
        assert_eq!(edited, expected);
    }
}

#[test]
fn a_bullet_becomes_a_heading_and_the_own_lines_follow_the_new_column() {
    assert_marker(
        &format!("- a\n  more\n  id:: {ID_A}\n"),
        0,
        BlockMarker::Heading { level: 2 },
        &format!("## a\n   more\n   id:: {ID_A}\n"),
    );
}

#[test]
fn a_heading_becomes_a_bullet_and_the_own_lines_follow_the_new_column() {
    assert_marker(
        &format!("### a\n    more\n    id:: {ID_A}\n"),
        0,
        BlockMarker::Bullet,
        &format!("- a\n  more\n  id:: {ID_A}\n"),
    );
}

#[test]
fn one_heading_level_becomes_another() {
    assert_marker(
        "### a\n    more\n",
        0,
        BlockMarker::Heading { level: 6 },
        "###### a\n       more\n",
    );
}

#[test]
fn a_bullet_keeps_the_character_the_file_wrote() {
    // Only `-` is a bullet marker; `*` and `+` are text, so there is no other spelling to keep.
    assert_marker("- a\n", 0, BlockMarker::Bullet, "- a\n");
}

#[test]
fn a_heading_of_the_same_level_changes_nothing() {
    assert_marker(
        "## a\n   more\n",
        0,
        BlockMarker::Heading { level: 2 },
        "## a\n   more\n",
    );
}

#[test]
fn an_empty_heading_becomes_a_bare_bullet() {
    // `## ` has no content, so the bullet needs no separator: the rendered marker line has none,
    // and the content column the property line follows is the narrower one that leaves.
    assert_marker(
        &format!("## \n   id:: {ID_A}\n"),
        0,
        BlockMarker::Bullet,
        &format!("-\n id:: {ID_A}\n"),
    );
}

#[test]
fn an_empty_bullet_becomes_a_heading_that_keeps_its_separator() {
    // `##` with no space after it is not a heading marker at all, so the separator stays even
    // though there is no content to separate.
    assert_marker(
        &format!("-\n id:: {ID_A}\n"),
        0,
        BlockMarker::Heading { level: 2 },
        &format!("## \n   id:: {ID_A}\n"),
    );
}

#[test]
fn a_heading_outside_the_six_levels_is_rejected() {
    let document = parse("- a\n");
    for level in [0, 7, u8::MAX] {
        assert_eq!(
            document
                .set_block_marker_text(BlockLocator::Path(&[0]), BlockMarker::Heading { level }),
            Err(EditError::InvalidHeadingLevel { level })
        );
    }
}

#[test]
fn children_keep_their_own_bytes_through_a_marker_change() {
    let after = assert_marker(
        &format!("- a\n  - child\n    id:: {ID_B}\n"),
        0,
        BlockMarker::Heading { level: 2 },
        &format!("## a\n  - child\n    id:: {ID_B}\n"),
    );
    assert_eq!(after.blocks()[0].children()[0].indent(), 2);
}

#[test]
fn a_property_line_can_end_a_page_with_or_without_a_final_newline() {
    // The page's only block is also its last line, so the property line has no following line
    // to take an ending from — the shape that used to index one line past the document.
    for (source, expected) in [
        ("- a\n", "- a\n  collapsed:: true\n"),
        ("- a", "- a\n  collapsed:: true"),
    ] {
        let before = parse(source);
        let edited = before
            .upsert_block_property_text(BlockLocator::Indices(&[0]), "collapsed", "true")
            .expect("the page's only block takes a property line");
        assert_eq!(edited, expected, "byte-exact output for {source:?}");
        assert_eq!(
            edited.ends_with('\n'),
            source.ends_with('\n'),
            "the final-newline state of {source:?} survives"
        );

        // The line reads back as a property of the same block, and the block carries the same
        // editable text and the same place in the page.
        let after = parse(&edited);
        assert_eq!(block_shapes(&after), block_shapes(&before));
        assert_eq!(after.blocks().len(), 1);
        let facts = PageFacts::extract(&after);
        let block = facts.blocks().first().expect("one block");
        assert_eq!(block.editable_text(), "a");
        assert_eq!(
            block.property("collapsed").map(|property| property.value()),
            Some("true")
        );
    }
}

#[test]
fn a_tab_indented_block_keeps_its_tab_and_pads_the_wider_marker() {
    // The block's own tab stays; the two extra characters the heading marker adds are spaces, so
    // the line still sits at the block's content column without gaining two indent levels.
    assert_marker(
        &format!("- parent\n\t- child\n\t  more\n\t  id:: {ID_A}\n"),
        1,
        BlockMarker::Heading { level: 2 },
        &format!("- parent\n\t## child\n\t   more\n\t   id:: {ID_A}\n"),
    );
}
