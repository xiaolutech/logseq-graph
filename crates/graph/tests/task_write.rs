//! Lossless task edits across the document, file, and indexed-query boundaries.

use std::fs;

use logseq_graph::document::{BlockLocator, EditError, PageDocument, PageFacts};
use logseq_graph::domain::{
    JournalDate, PlanningKind, Priority, QueryContext, QueryOutcome, TaskEdit, TaskMarker,
};
use logseq_graph::engine::WriteError;

mod support;

use support::{selector_at, TempGraph};

#[test]
fn task_changes_preserve_mixed_endings_drawers_properties_and_children() {
    let fixture = TempGraph::new("task-edits");
    let path = "pages/work.md";
    let original = concat!(
        "\u{feff}- Parent\r\n",
        "\t- DOING  [#a]   write TODO\r\n",
        "\t  note:: untouched\n",
        "\t  scheduled:  <2026-08-13 Thu 09:30> DEADLINE: <2026-08-17 Mon> tail\r\n",
        "\t  :LOGBOOK:\n",
        "\t  CLOCK: [2026-08-13 Thu 10:10:01]--[2026-08-13 Thu 10:20:03] =>  00:10:02\n",
        "\t  CLOCK: [2026-08-13 Thu 10:30]\r\n",
        "\t  :END:\r\n",
        "\t\t- child\r\n",
        "- final"
    );
    fixture.write(path, original);
    let mut graph = fixture.open();
    let mut selector = selector_at(&mut graph, "work", 1);
    for edit in [
        TaskEdit::SetMarker(TaskMarker::Now),
        TaskEdit::SetPriority(Some(Priority::C)),
        TaskEdit::SetPlanning {
            kind: PlanningKind::Scheduled,
            timestamp: "<2026-08-14 Fri 09:30>",
        },
        TaskEdit::ToggleDone {
            reopen_as: TaskMarker::Later,
        },
    ] {
        let result = graph
            .edit_task(&selector, edit)
            .expect("commit task edit")
            .into_value();
        selector = result.selector().clone();
    }
    let committed = fs::read_to_string(fixture.graph_root().join(path)).expect("read file");
    assert_eq!(
        committed,
        original
            .replace("DOING  [#a]", "DONE  [#C]")
            .replace("2026-08-13 Thu 09:30", "2026-08-14 Fri 09:30")
    );
    let context = QueryContext::new(JournalDate::new(2026, 8, 14).expect("date"), 10);
    let result = graph
        .query(
            "(task DONE) (priority C) (between scheduled today today)",
            &context,
        )
        .expect("query committed task")
        .into_value();
    let QueryOutcome::Blocks(blocks) = result.outcome() else {
        panic!("expected blocks")
    };
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].selector(), &selector);
    let facts = PageFacts::extract(&PageDocument::parse(&committed));
    let clocks = facts.blocks()[1].clock_entries();
    assert_eq!(clocks.len(), 2);
    assert_eq!(clocks[0].start, "2026-08-13 Thu 10:10:01");
    assert_eq!(clocks[0].end, Some("2026-08-13 Thu 10:20:03"));
    assert_eq!(clocks[0].duration, Some("00:10:02"));
    assert_eq!(clocks[1].start, "2026-08-13 Thu 10:30");
    assert_eq!(clocks[1].end, None);
    graph
        .edit_task(
            &selector,
            TaskEdit::ToggleDone {
                reopen_as: TaskMarker::Later,
            },
        )
        .expect("reopen done task");
    assert_eq!(
        fs::read_to_string(fixture.graph_root().join(path)).expect("read file"),
        committed.replacen("DONE  [#C]", "LATER  [#C]", 1)
    );
}

#[test]
fn task_creation_and_planning_insert_preserve_the_missing_final_newline() {
    let fixture = TempGraph::new("task-planning-insert");
    let path = "pages/work.md";
    fixture.write(path, "- item");
    let mut graph = fixture.open();
    let selector = selector_at(&mut graph, "work", 0);
    let mut result = graph
        .edit_task(&selector, TaskEdit::SetMarker(TaskMarker::Todo))
        .expect("make a task")
        .into_value();
    for edit in [
        TaskEdit::SetPriority(Some(Priority::B)),
        TaskEdit::SetPriority(None),
        TaskEdit::SetPlanning {
            kind: PlanningKind::Deadline,
            timestamp: "<2026-08-13 Thu 09:00 +1m>",
        },
    ] {
        result = graph
            .edit_task(result.selector(), edit)
            .expect("edit task")
            .into_value();
    }
    let expected = "- TODO item\n  DEADLINE: <2026-08-13 Thu 09:00 +1m>";
    assert!(matches!(
        graph.edit_task(
            result.selector(),
            TaskEdit::ToggleDone {
                reopen_as: TaskMarker::Todo
            }
        ),
        Err(WriteError::Edit(EditError::RepeatingTask))
    ));
    assert!(matches!(
        graph.edit_task(
            result.selector(),
            TaskEdit::SetPlanning {
                kind: PlanningKind::Deadline,
                timestamp: "<2026-02-31 Tue>",
            }
        ),
        Err(WriteError::Edit(EditError::InvalidPlanningTimestamp))
    ));
    assert_eq!(
        fs::read_to_string(fixture.graph_root().join(path)).expect("read file"),
        expected
    );
}

#[test]
fn a_task_marker_preserves_the_fenced_code_and_durable_id() {
    let source = "- ```rust\r\n  code()\n  ```\r\n  id:: 12345678-1234-1234-1234-123456789abc";
    let page = PageDocument::parse(source);
    let original = PageFacts::extract(&page).blocks()[0].durable_id();
    assert!(original.is_some());
    let edited = page
        .edit_task_text(
            BlockLocator::Path(&[0]),
            TaskEdit::SetMarker(TaskMarker::Todo),
        )
        .expect("add marker without hiding the fence");
    assert_eq!(
        PageFacts::extract(&PageDocument::parse(&edited)).blocks()[0].durable_id(),
        original
    );
    assert_eq!(edited, format!("- TODO \r\n  {}", &source[2..]));
}

#[test]
fn task_priority_edits_follow_the_marker_across_lines() {
    let source = "- TODO\r\n  \n  [#a]  details\r\n  note:: untouched";
    let page = PageDocument::parse(source);
    assert_eq!(
        PageFacts::extract(&page).blocks()[0].priority(),
        Some(Priority::A)
    );
    let locator = BlockLocator::Path(&[0]);
    let changed = page
        .edit_task_text(locator.clone(), TaskEdit::SetPriority(Some(Priority::C)))
        .expect("replace the priority on a continuation");
    assert_eq!(changed, source.replace("[#a]", "[#C]"));
    let cleared = PageDocument::parse(&changed)
        .edit_task_text(locator.clone(), TaskEdit::SetPriority(None))
        .expect("clear the priority on a continuation");
    assert_eq!(cleared, source.replace("[#a]  ", ""));
    let added = PageDocument::parse(&cleared)
        .edit_task_text(locator, TaskEdit::SetPriority(Some(Priority::B)))
        .expect("add priority when task content starts on a continuation");
    assert_eq!(added, cleared.replacen("TODO", "TODO [#B]", 1));
}

#[test]
fn code_quotes_and_unclosed_drawers_do_not_supply_clock_entries() {
    let page = PageDocument::parse(concat!(
        "- TODO code\n  ```\n  :LOGBOOK:\n",
        "  CLOCK: [2026-08-13 Thu 10:30]\n  :END:\n  ```\n",
        "- TODO quote\n  > :LOGBOOK:\n  > CLOCK: [2026-08-13 Thu 10:30]\n  > :END:\n",
        "- TODO unclosed\n  :LOGBOOK:\n  CLOCK: [2026-08-13 Thu 10:30]\n",
    ));
    for block in PageFacts::extract(&page).blocks() {
        assert!(block.clock_entries().is_empty());
    }
}
