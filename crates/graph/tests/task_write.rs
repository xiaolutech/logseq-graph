//! Lossless task edits across the document, file, and indexed-query boundaries.

use std::fs;
use std::process::Command;
use std::sync::Arc;

use logseq_graph::document::{BlockLocator, EditError, PageDocument, PageFacts};
use logseq_graph::domain::{
    BlockSelector, Cadence, JournalDate, PlanningKind, Priority, QueryContext, QueryOutcome,
    RepeatUnit, Repetition, TaskEdit, TaskMarker, TaskTime,
};
use logseq_graph::engine::{Graph, OpenOptions, ScanState, WriteError};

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
fn planning_day_preserves_the_written_range_repeater_and_other_field() {
    let fixture = TempGraph::new("task-planning-day");
    let path = "pages/work.md";
    let original = concat!(
        "- TODO item\r\n",
        "  owner:: Studio\n",
        "  scheduled:  [2026-08-13  Thu 09:30-10:45 .+1d] DEADLINE: <2026-08-17 Mon>\r\n",
        "  :LOGBOOK:\r\n",
        "  CLOCK: [2026-08-13 Thu 09:30]\r\n",
        "  :END:\r\n",
        "  - child"
    );
    fixture.write(path, original);
    let mut graph = fixture.open();
    let selector = selector_at(&mut graph, "work", 0);
    let moved = graph
        .edit_task(
            &selector,
            TaskEdit::SetPlanningDay {
                kind: PlanningKind::Scheduled,
                day: JournalDate::new(2027, 3, 5),
            },
        )
        .expect("move scheduled day")
        .into_value();
    let read = || fs::read_to_string(fixture.graph_root().join(path)).expect("read file");
    let moved_source = original.replace("2026-08-13  Thu", "2027-03-05  Fri");
    assert_eq!(read(), moved_source);
    let cleared = graph
        .edit_task(
            moved.selector(),
            TaskEdit::SetPlanningDay {
                kind: PlanningKind::Scheduled,
                day: None,
            },
        )
        .expect("clear only scheduled")
        .into_value();
    let cleared_source =
        moved_source.replace("scheduled:  [2027-03-05  Fri 09:30-10:45 .+1d] ", "");
    assert_eq!(read(), cleared_source);
    graph
        .edit_task(
            cleared.selector(),
            TaskEdit::SetPlanningDay {
                kind: PlanningKind::Deadline,
                day: None,
            },
        )
        .expect("clear standalone deadline");
    assert_eq!(
        read(),
        cleared_source.replace("  DEADLINE: <2026-08-17 Mon>\r\n", "")
    );
}

#[test]
fn planning_day_can_insert_and_clear_at_end_without_adding_a_newline() {
    let fixture = TempGraph::new("task-planning-day-eof");
    let path = "pages/work.md";
    fixture.write(path, "- TODO item");
    let mut graph = fixture.open();
    let selector = selector_at(&mut graph, "work", 0);
    let dated = graph
        .edit_task(
            &selector,
            TaskEdit::SetPlanningDay {
                kind: PlanningKind::Deadline,
                day: JournalDate::new(2028, 2, 29),
            },
        )
        .expect("insert deadline")
        .into_value();
    let read = || fs::read_to_string(fixture.graph_root().join(path)).expect("read file");
    assert_eq!(read(), "- TODO item\n  DEADLINE: <2028-02-29 Tue>");
    graph
        .edit_task(
            dated.selector(),
            TaskEdit::SetPlanningDay {
                kind: PlanningKind::Deadline,
                day: None,
            },
        )
        .expect("remove deadline");
    assert_eq!(read(), "- TODO item");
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

/// A `:LOGBOOK:` with no `:END:` is not a drawer to write into: Logseq's `insert-drawer` looks
/// for the end line, finds none and hands the body back unchanged, so an entry is dropped rather
/// than opening a second drawer above the malformed one. The marker and the stamp still change.
#[test]
fn an_unclosed_logbook_takes_no_entry_and_no_new_drawer() {
    let source = concat!(
        "- TODO x\n",
        "  SCHEDULED: <2026-12-06 Sun .+1d>\n",
        "  :LOGBOOK:\n",
        "  * State \"DONE\" from \"TODO\" [2026-12-01 Tue 10:00]"
    );
    let document = PageDocument::parse(source);
    let completed = document
        .edit_task_text_at(
            BlockLocator::Path(&[0]),
            TaskEdit::ToggleDone {
                reopen_as: TaskMarker::Todo,
            },
            task_time_on(2026, 12, 6, 14, 12),
            true,
            false,
        )
        .expect("complete with a malformed drawer");
    assert_eq!(
        completed,
        "- TODO x\n  SCHEDULED: <2026-12-07 Mon .+1d>\n  :LOGBOOK:\n  * State \"DONE\" from \"TODO\" [2026-12-01 Tue 10:00]"
    );

    // Clocking in goes through the same `insert-drawer` shape and must not invent a drawer either.
    let clocked_in = PageDocument::parse(concat!(
        "- TODO x\n",
        "  :LOGBOOK:\n",
        "  * State \"DONE\" from \"TODO\" [2026-12-01 Tue 10:00]"
    ))
    .edit_task_text_at(
        BlockLocator::Path(&[0]),
        TaskEdit::SetMarker(TaskMarker::Doing),
        task_time_on(2026, 12, 6, 14, 12),
        true,
        false,
    )
    .expect("clock in with a malformed drawer");
    assert_eq!(
        clocked_in,
        "- DOING x\n  :LOGBOOK:\n  * State \"DONE\" from \"TODO\" [2026-12-01 Tue 10:00]"
    );
}

#[test]
fn structured_clock_entries_follow_the_logseq_0109_drawer_probe() {
    let source = concat!(
        "- TODO task\r\n",
        "  CLOCK: [2025-02-10 Mon 09:00:10]\n",
        "  :LOGBOOK:\r\n",
        "  CLOCK: [2025-02-10 Mon 09:00:10]--[2025-02-10 Mon 10:11:12] =>  00:00:30\n",
        "  CLOCK: [2025-02-10 Mon 09:00:10]\r\n",
        "  CLOCK: [2025-02-10 Mon 23:58]--[2025-02-11 Tue 00:03]\r\n",
        "  CLOCK:\t[2025-02-10  Mon\t9:05]  --  [2025-02-10 Mon 10:11]  => \t01:06  \n",
        "  CLOCK: [2025-02-10 Mon 99:00]\n",
        "  * State \"DONE\" from \"DOING\" [2025-02-10 Mon 10:11]\n",
        "  CLOCK: [2025-02-10 Mon 10:11]--[2025-02-10 Mon 09:05] => 01:06\n",
        "  :END:\n",
        "  :LOGBOOK:\n",
        "  CLOCK: [2025-02-10 Mon 09:00:10]\n",
    );
    let facts = PageFacts::extract(&PageDocument::parse(source));
    let block = &facts.blocks()[0];
    let structured = block.structured_clock_entries();
    assert_eq!(structured.len(), 5);
    assert_eq!(
        structured
            .iter()
            .map(|entry| entry.written)
            .collect::<Vec<_>>(),
        block.clock_entries()
    );
    assert_eq!(
        structured
            .iter()
            .map(|entry| entry.duration_seconds)
            .collect::<Vec<_>>(),
        [Some(4262), None, Some(300), Some(3960), None]
    );
    assert_eq!(structured[0].start, task_time(9, 0, 10));
    assert_eq!(structured[0].end, Some(task_time(10, 11, 12)));
    assert_eq!(structured[0].written.duration, Some("00:00:30"));
    assert_eq!(structured[1].start, task_time(9, 0, 10));
    assert_eq!(structured[1].end, None);
    assert_eq!(structured[1].written.duration, None);
    assert_eq!(structured[2].start, task_time(23, 58, 0));
    let midnight = structured[2].end.expect("clock crosses midnight");
    assert_eq!(midnight.day(), JournalDate::new(2025, 2, 11).expect("day"));
    assert_eq!(midnight.time(), (0, 3, 0));
    assert_eq!(structured[2].written.duration, None);
    assert_eq!(structured[3].start, task_time(9, 5, 0));
    assert_eq!(structured[3].end, Some(task_time(10, 11, 0)));
    assert_eq!(structured[3].written.start, "2025-02-10  Mon\t9:05");
    assert_eq!(structured[4].end, Some(task_time(9, 5, 0)));
    assert_eq!(block.completion_stamps(), ["2025-02-10 Mon 10:11"]);
}

#[test]
fn completion_stamps_come_only_from_closed_logbook_drawers() {
    let page = PageDocument::parse(concat!(
        "- DONE target\n",
        "  * State \"DONE\" from \"DOING\" [2026-08-13 Thu 09:30]\n",
        "  :LOGBOOK:\n",
        "  * State \"DONE\" from \"DOING\" [2026-08-13 Thu 10:30]\n",
        "  * State \"DOING\" from \"TODO\" [2026-08-13 Thu 11:30]\n",
        "  * State \"DONE\" from \"NOW\" [2026-08-13 Thu 12:30:10]\n",
        "  * State \"DONE\" from \"DOING\" [2026-08-13 Thu 99:30]\n",
        "  :END:\n",
        "  :LOGBOOK:\n",
        "  * State \"DONE\" from \"NOW\" [2026-08-13 Thu 13:30]\n",
    ));
    let facts = PageFacts::extract(&page);
    assert_eq!(
        facts.blocks()[0].completion_stamps(),
        ["2026-08-13 Thu 10:30", "2026-08-13 Thu 12:30:10"]
    );
}

fn task_time(hour: u8, minute: u8, second: u8) -> TaskTime {
    TaskTime::new(
        JournalDate::new(2025, 2, 10).expect("day"),
        hour,
        minute,
        second,
    )
    .expect("local time")
}

fn task_time_on(year: i64, month: u32, day: u32, hour: u8, minute: u8) -> TaskTime {
    TaskTime::new(
        JournalDate::new(year, month, day).expect("day"),
        hour,
        minute,
        0,
    )
    .expect("local time")
}

#[test]
fn clocking_preserves_the_continuation_priority() {
    let document = PageDocument::parse("- TODO\r\n  \n  [#A] work");
    let result = document
        .edit_task_text_at(
            BlockLocator::Path(&[0]),
            TaskEdit::SetMarker(TaskMarker::Doing),
            task_time(10, 11, 12),
            true,
            true,
        )
        .expect("clock in without displacing the priority");
    assert_eq!(
        result,
        "- DOING\r\n  \n  [#A] work\n  :LOGBOOK:\n  CLOCK: [2025-02-10 Mon 10:11:12]\n  :END:"
    );
}

#[test]
fn clocking_with_standalone_closed_keeps_logseq_drawer_order() {
    // https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/util/drawer.cljs#L41-L66
    let document = PageDocument::parse("- TODO work\n  CLOSED: [2025-02-09 Sun]");
    let result = document
        .edit_task_text_at(
            BlockLocator::Path(&[0]),
            TaskEdit::SetMarker(TaskMarker::Doing),
            task_time(10, 11, 12),
            true,
            true,
        )
        .expect("clock in with standalone CLOSED");
    assert_eq!(
        result,
        "- DOING work\n  :LOGBOOK:\n  CLOCK: [2025-02-10 Mon 10:11:12]\n  :END:\n  CLOSED: [2025-02-09 Sun]"
    );
}

#[test]
fn task_clock_uses_the_configuration_published_by_a_rescan() {
    let fixture = TempGraph::new("task-clock-config-rescan");
    let path = "pages/work.md";
    fixture.write(path, "- TODO work\n");
    let state = Arc::new(ScanState::new());
    let mut scanner =
        Graph::open(fixture.options().with_scan_state(Arc::clone(&state))).expect("scanner");
    let mut writer = Graph::open(
        OpenOptions::new(fixture.graph_root(), fixture.root().join("writer.db"))
            .with_scan_state(state),
    )
    .expect("writer");
    let selector = selector_at(&mut writer, "work", 0);
    fixture.write_config("{:feature/enable-timetracking? false}");
    scanner.rescan().expect("publish clock configuration");
    writer
        .edit_task_at(
            &selector,
            TaskEdit::SetMarker(TaskMarker::Doing),
            task_time(10, 11, 12),
        )
        .expect("write marker with the published clock configuration");
    assert_eq!(
        fs::read_to_string(fixture.graph_root().join(path)).expect("read file"),
        "- DOING work\n"
    );
}

#[test]
fn hourly_recurrences_advance_by_elapsed_time_across_dst() {
    const CHILD: &str = "LOGSEQ_GRAPH_HOURLY_DST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "hourly_recurrences_advance_by_elapsed_time_across_dst",
            ])
            .env(CHILD, "1")
            .env("TZ", "America/New_York")
            .output()
            .expect("run the test in New York time");
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    // https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/handler/repeated.cljs#L68-L108
    // https://github.com/google/closure-library/blob/0726fdeb/closure/goog/date/date.js#L1744-L1757
    let day = JournalDate::new(2025, 3, 9).expect("DST transition day");
    for (repeater, hour, minute, expected_hour) in [
        ("+1h", 1, 45, "03"),
        ("++1h", 1, 45, "03"),
        (".+2h", 3, 45, "04"),
    ] {
        let source = format!("- TODO work\n  SCHEDULED: <{day} Sun 01:30 {repeater}>");
        let result = PageDocument::parse(&source)
            .edit_task_text_at(
                BlockLocator::Path(&[0]),
                TaskEdit::ToggleDone {
                    reopen_as: TaskMarker::Todo,
                },
                TaskTime::new(day, hour, minute, 0).expect("completion time"),
                false,
                true,
            )
            .expect("complete recurrence");
        assert!(
            result.contains(&format!(
                "SCHEDULED: <{day} Sun {expected_hour}:30 {repeater}>"
            )),
            "{result}"
        );
    }
}

/// Day and week repeaters count calendar days, so they keep the written wall clock across a
/// daylight-saving change instead of drifting by an hour the way an elapsed-time step would.
#[test]
fn day_and_week_recurrences_keep_their_written_clock_across_dst() {
    const CHILD: &str = "LOGSEQ_GRAPH_DAILY_DST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "day_and_week_recurrences_keep_their_written_clock_across_dst",
            ])
            .env(CHILD, "1")
            .env("TZ", "America/New_York")
            .output()
            .expect("run the test in New York time");
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    // 2026-11-01 02:00 ends daylight saving in New York: from Oct 25 09:00 the wall clock is
    // 6d23h30m and the real time 7d0h30m. The step counts calendar days, so it lands on Nov 1 at
    // 09:00 (not Nov 2) and keeps the hour.
    for (repeater, next) in [
        (".+1d", "2026-11-01 Sun 09:00 .+1d"),
        (".+1w", "2026-11-01 Sun 09:00 .+1w"),
    ] {
        let source = format!("- TODO work\n  SCHEDULED: <2026-10-25 Sun 09:00 {repeater}>");
        let result = PageDocument::parse(&source)
            .edit_task_text_at(
                BlockLocator::Path(&[0]),
                TaskEdit::ToggleDone {
                    reopen_as: TaskMarker::Todo,
                },
                task_time_on(2026, 11, 1, 8, 30),
                false,
                false,
            )
            .expect("complete recurrence");
        assert!(result.contains(&format!("SCHEDULED: <{next}>")), "{result}");
    }

    // 2026-03-08 02:00 starts daylight saving: a weekly step that would land at 09:00 is still
    // before the 09:30 completion, so it moves a whole week rather than the same day.
    let result = PageDocument::parse("- TODO work\n  SCHEDULED: <2026-03-01 Sun 09:00 .+1w>")
        .edit_task_text_at(
            BlockLocator::Path(&[0]),
            TaskEdit::ToggleDone {
                reopen_as: TaskMarker::Todo,
            },
            task_time_on(2026, 3, 8, 9, 30),
            false,
            false,
        )
        .expect("complete recurrence");
    assert!(
        result.contains("SCHEDULED: <2026-03-15 Sun 09:00 .+1w>"),
        "{result}"
    );
}

#[test]
fn repeating_completion_uses_the_logseq_0109_cadence_and_records_state() {
    // https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/handler/repeated.cljs#L68-L108
    // https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/handler/editor.cljs#L675-L717
    let cases = [
        (
            "DOING",
            "TODO",
            "2025-01-31 Fri 23:30 +2h",
            "2025-02-01 Sat 01:30 +2h",
        ),
        ("NOW", "LATER", "2025-01-31 Fri +1m", "2025-02-28 Fri +1m"),
        ("TODO", "TODO", "2024-02-29 Thu +1y", "2025-02-28 Fri +1y"),
        (
            "LATER",
            "LATER",
            "2025-02-01 Sat ++2d",
            "2025-02-03 Mon ++2d",
        ),
        ("TODO", "TODO", "2025-02-11 Tue ++1d", "2025-02-11 Tue ++1d"),
        (
            "TODO",
            "TODO",
            "2025-01-20 Mon 09:00 .+1w",
            "2025-02-17 Mon 09:00 .+1w",
        ),
        ("TODO", "TODO", "2025-02-09 Sun .+1d", "2025-02-11 Tue .+1d"),
        ("TODO", "TODO", "2024-12-31 Tue .+1m", "2025-02-28 Fri .+1m"),
        ("TODO", "TODO", "2019-02-28 Thu .+1y", "2025-02-28 Fri .+1y"),
    ];
    for (before, after, old, next) in cases {
        let fixture = TempGraph::new("repeat-task");
        let path = "pages/work.md";
        fixture.write("logseq/config.edn", "{:feature/enable-timetracking? false}");
        fixture.write(path, format!("- {before} recurring\r\n  SCHEDULED: <{old}> DEADLINE: <{old}>\n  note:: untouched\r\n  - child"));
        let mut graph = fixture.open();
        let selector = selector_at(&mut graph, "work", 0);
        graph
            .edit_task_at(
                &selector,
                TaskEdit::ToggleDone {
                    reopen_as: TaskMarker::Waiting,
                },
                task_time(10, 11, 12),
            )
            .expect("complete recurrence");
        assert_eq!(fs::read_to_string(fixture.graph_root().join(path)).expect("read file"), format!("- {after} recurring\r\n  SCHEDULED: <{next}> DEADLINE: <{next}>\n  note:: untouched\r\n  :LOGBOOK:\r\n  * State \"DONE\" from \"{before}\" [2025-02-10 Mon 10:11]\r\n  :END:\r\n  - child"));
    }
}

/// A block whose drawer already records an occurrence takes a second line: completing again
/// advances from the date the first completion left and appends rather than rewriting it.
#[test]
fn a_second_completion_appends_its_own_state_line() {
    let fixture = TempGraph::new("repeat-second");
    let path = "pages/work.md";
    fixture.write(
        path,
        "- TODO water plants\n  SCHEDULED: <2026-12-07 Mon .+1d>\n  :LOGBOOK:\n  * State \"DONE\" from \"TODO\" [2026-12-06 Sun 14:12]\n  :END:",
    );
    let mut graph = fixture.open();
    let selector = selector_at(&mut graph, "work", 0);
    graph
        .edit_task_at(
            &selector,
            TaskEdit::ToggleDone {
                reopen_as: TaskMarker::Todo,
            },
            task_time_on(2026, 12, 6, 14, 30),
        )
        .expect("complete the next occurrence");
    assert_eq!(
        fs::read_to_string(fixture.graph_root().join(path)).expect("read file"),
        "- TODO water plants\n  SCHEDULED: <2026-12-08 Tue .+1d>\n  :LOGBOOK:\n  * State \"DONE\" from \"TODO\" [2026-12-06 Sun 14:12]\n  * State \"DONE\" from \"TODO\" [2026-12-06 Sun 14:30]\n  :END:"
    );
}

#[test]
fn recurring_completion_edits_only_the_written_timestamp_fields_and_clock_end() {
    let fixture = TempGraph::new("repeat-source-ranges");
    let path = "pages/work.md";
    fixture.write(
        "logseq/config.edn",
        "{:logbook/settings {:with-second-support? false}}",
    );
    let source = concat!(
        "- DOING\twork 🐈\r\n",
        "  html:: <2025-02-10 Mon 09:05 +1d>\n",
        "  scheduled:\t[ 2025-02-10\tmonday  9:5-10:45\t+01d/2d ]  DEADLINE: <2025-02-10 Mon 09:05 +1d>\r\n",
        "  :logbook:\n",
        "  CLOCK:\t[2025-02-10  Mon\t9:05]\t \r\n",
        "  :end:\r\n",
        "  - child"
    );
    fixture.write(path, source);
    let mut graph = fixture.open();
    let selector = selector_at(&mut graph, "work", 0);
    graph
        .edit_task_at(
            &selector,
            TaskEdit::ToggleDone {
                reopen_as: TaskMarker::Todo,
            },
            task_time(10, 11, 12),
        )
        .expect("complete both written repeaters and close the clock");
    let expected = concat!(
        "- TODO\twork 🐈\r\n",
        "  html:: <2025-02-10 Mon 09:05 +1d>\n",
        "  scheduled:\t[ 2025-02-11\tTue  9:5-10:45\t+01d/2d ]  DEADLINE: <2025-02-11 Tue 09:05 +1d>\r\n",
        "  :logbook:\n",
        "  CLOCK:\t[2025-02-10  Mon\t9:05]--[2025-02-10 Mon 10:11] =>  01:06\t \r\n",
        "  * State \"DONE\" from \"DOING\" [2025-02-10 Mon 10:11]\r\n",
        "  :end:\r\n",
        "  - child"
    );
    assert_eq!(
        fs::read_to_string(fixture.graph_root().join(path)).expect("read file"),
        expected
    );
}

#[test]
fn logseq_0109_clock_transitions_preserve_the_drawer_and_config() {
    // https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/handler/editor.cljs#L255-L283
    // https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/util/clock.cljs#L45-L93
    // https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/state.cljs#L599-L601
    for enabled in [true, false] {
        let fixture = TempGraph::new("clock-task");
        let path = "pages/work.md";
        if !enabled {
            fixture.write("logseq/config.edn", "{:feature/enable-timetracking? false}");
        }
        fixture.write(path, "- TODO work\n  note:: untouched\n  - child");
        let mut graph = fixture.open();
        let selector = selector_at(&mut graph, "work", 0);
        let started = graph
            .edit_task_at(
                &selector,
                TaskEdit::SetMarker(TaskMarker::Doing),
                task_time(10, 11, 12),
            )
            .expect("clock in")
            .into_value();
        let drawer = if enabled {
            "  :LOGBOOK:\n  CLOCK: [2025-02-10 Mon 10:11:12]\n  :END:\n"
        } else {
            ""
        };
        assert_eq!(
            fs::read_to_string(fixture.graph_root().join(path)).expect("read file"),
            format!("- DOING work\n  note:: untouched\n{drawer}  - child")
        );
        let waiting = graph
            .edit_task_at(
                started.selector(),
                TaskEdit::SetMarker(TaskMarker::Waiting),
                task_time(10, 20, 0),
            )
            .expect("wait")
            .into_value();
        let doing = graph
            .edit_task_at(
                waiting.selector(),
                TaskEdit::SetMarker(TaskMarker::Doing),
                task_time(10, 21, 0),
            )
            .expect("resume")
            .into_value();
        assert_eq!(
            fs::read_to_string(fixture.graph_root().join(path)).expect("read file"),
            format!("- DOING work\n  note:: untouched\n{drawer}  - child")
        );
        graph
            .edit_task_at(
                doing.selector(),
                TaskEdit::ToggleDone {
                    reopen_as: TaskMarker::Todo,
                },
                task_time(11, 13, 15),
            )
            .expect("complete");
        let drawer = if enabled {
            "  :LOGBOOK:\n  CLOCK: [2025-02-10 Mon 10:11:12]--[2025-02-10 Mon 11:13:15] =>  01:02:03\n  :END:\n"
        } else {
            ""
        };
        assert_eq!(
            fs::read_to_string(fixture.graph_root().join(path)).expect("read file"),
            format!("- DONE work\n  note:: untouched\n{drawer}  - child")
        );
    }
}

#[test]
fn recurring_completion_closes_the_last_open_clock_even_with_tracking_disabled() {
    // https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/handler/editor.cljs#L687-L703
    // https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/util/clock.cljs#L45-L93
    let fixture = TempGraph::new("repeat-clock");
    let path = "pages/work.md";
    fixture.write(
        "logseq/config.edn",
        "{:feature/enable-timetracking? false :logbook/settings {:with-second-support? false}}",
    );
    let source = "- NOW work\n  DEADLINE: <2025-02-01 Sat +1d>\n  :LOGBOOK:\n  CLOCK: [2025-02-10 Mon 09:00]\n  :END:";
    fixture.write(path, source);
    let mut graph = fixture.open();
    let selector = selector_at(&mut graph, "work", 0);
    graph
        .edit_task_at(
            &selector,
            TaskEdit::ToggleDone {
                reopen_as: TaskMarker::Todo,
            },
            task_time(10, 11, 12),
        )
        .expect("repeat and close clock");
    assert_eq!(fs::read_to_string(fixture.graph_root().join(path)).expect("read file"), "- LATER work\n  DEADLINE: <2025-02-02 Sun +1d>\n  :LOGBOOK:\n  CLOCK: [2025-02-10 Mon 09:00]--[2025-02-10 Mon 10:11] =>  01:11\n  * State \"DONE\" from \"NOW\" [2025-02-10 Mon 10:11]\n  :END:");
}

/// Every repeater write keeps the day, weekday, start time, time range, label spelling and line
/// endings of the stamp it edits, and leaves the other planning field alone.
#[test]
fn repeater_edits_touch_only_the_repeater_token() {
    let fixture = TempGraph::new("task-repeater");
    let path = "pages/work.md";
    let original = concat!(
        "- TODO item\r\n",
        "  scheduled:  <2026-08-13 Thu 09:30-11:00> DEADLINE: <2026-08-17 Mon .+1d>\r\n",
        "  - child\r\n",
    );
    fixture.write(path, original);
    let mut graph = fixture.open();
    let mut selector = selector_at(&mut graph, "work", 0);
    let edit = |graph: &mut Graph, selector: &BlockSelector, edit: TaskEdit<'_>| {
        let next = graph
            .edit_task(selector, edit)
            .expect("edit the repeater")
            .into_value();
        next.selector().clone()
    };
    let read = || fs::read_to_string(fixture.graph_root().join(path)).expect("read file");

    // Set one on a stamp that has none: it lands after the written range, inside the brackets.
    selector = edit(
        &mut graph,
        &selector,
        TaskEdit::SetRepeater {
            kind: PlanningKind::Scheduled,
            repeater: Some(".+2w"),
        },
    );
    assert_eq!(
        read(),
        original.replace("09:30-11:00>", "09:30-11:00 .+2w>")
    );

    // Replace it in place, cadence and count included.
    selector = edit(
        &mut graph,
        &selector,
        TaskEdit::SetRepeater {
            kind: PlanningKind::Scheduled,
            repeater: Some("++3d"),
        },
    );
    assert_eq!(
        read(),
        original.replace("09:30-11:00>", "09:30-11:00 ++3d>")
    );

    // The other field keeps its own repeater, which this edit never touched.
    assert!(read().contains("DEADLINE: <2026-08-17 Mon .+1d>"));

    // Clear it: the token goes with the separator before it.
    selector = edit(
        &mut graph,
        &selector,
        TaskEdit::SetRepeater {
            kind: PlanningKind::Scheduled,
            repeater: None,
        },
    );
    assert_eq!(read(), original);

    // Nothing written, nothing asked for: the file stays byte-identical.
    selector = edit(
        &mut graph,
        &selector,
        TaskEdit::SetRepeater {
            kind: PlanningKind::Scheduled,
            repeater: None,
        },
    );
    assert_eq!(read(), original);

    // Clearing the field that does carry one removes exactly that token.
    edit(
        &mut graph,
        &selector,
        TaskEdit::SetRepeater {
            kind: PlanningKind::Deadline,
            repeater: None,
        },
    );
    assert_eq!(
        read(),
        original.replace(
            " DEADLINE: <2026-08-17 Mon .+1d>",
            " DEADLINE: <2026-08-17 Mon>"
        )
    );
}

#[test]
fn a_repeater_needs_a_stamp_and_a_spelling_the_grammar_accepts() {
    let fixture = TempGraph::new("task-repeater-refused");
    let path = "pages/work.md";
    let original = "- TODO item\n  SCHEDULED: <2026-08-13 Thu>\n";
    fixture.write(path, original);
    let mut graph = fixture.open();
    let selector = selector_at(&mut graph, "work", 0);
    let read = || fs::read_to_string(fixture.graph_root().join(path)).expect("read file");

    // A field with no timestamp has nowhere to put a repeater.
    assert!(matches!(
        graph.edit_task(
            &selector,
            TaskEdit::SetRepeater {
                kind: PlanningKind::Deadline,
                repeater: Some("+1w"),
            }
        ),
        Err(WriteError::Edit(EditError::InvalidTaskEdit))
    ));
    assert_eq!(read(), original);

    // A spelling the grammar does not accept is refused before any byte is written. The `/…`
    // warning suffix is included on purpose: it states its own unit, so it is not a repeater.
    for spelling in ["1w", "+1x", "+0d", "+1w/3d", ""] {
        assert!(
            matches!(
                graph.edit_task(
                    &selector,
                    TaskEdit::SetRepeater {
                        kind: PlanningKind::Scheduled,
                        repeater: Some(spelling),
                    }
                ),
                Err(WriteError::Edit(EditError::InvalidPlanningTimestamp))
            ),
            "{spelling:?} was accepted"
        );
        assert_eq!(read(), original, "{spelling:?} wrote something");
    }
}

#[test]
fn a_warning_suffix_survives_a_rhythm_change_and_goes_with_a_clear() {
    // `+1m/3d` warns three days ahead; its `d` is not the repeater's unit. Changing the rhythm
    // keeps the warning, because the caller changed how often — not whether to warn. Clearing
    // takes the whole token, suffix included, because "no repeat" means the stamp has none.
    let fixture = TempGraph::new("task-repeater-suffix");
    let path = "pages/work.md";
    let original = "- TODO item\n  SCHEDULED: <2026-08-13 Thu 09:00 +1m/3d>\n";
    fixture.write(path, original);
    let mut graph = fixture.open();
    let selector = selector_at(&mut graph, "work", 0);
    let read = || fs::read_to_string(fixture.graph_root().join(path)).expect("read file");

    let replaced = graph
        .edit_task(
            &selector,
            TaskEdit::SetRepeater {
                kind: PlanningKind::Scheduled,
                repeater: Some("++2w"),
            },
        )
        .expect("replace the rhythm")
        .into_value();
    assert_eq!(
        read(),
        original.replace("+1m/3d", "++2w/3d"),
        "changing how often must not stop the task warning ahead"
    );

    // Clearing takes the whole token: "no repeat" means the stamp carries none, warning included.
    let suffixed = replaced;
    graph
        .edit_task(
            suffixed.selector(),
            TaskEdit::SetRepeater {
                kind: PlanningKind::Scheduled,
                repeater: None,
            },
        )
        .expect("clear the whole token");
    assert_eq!(
        read(),
        original.replace(" +1m/3d", ""),
        "clearing must take the suffix too"
    );
}

#[test]
fn a_warning_suffixed_repeater_still_states_how_often_it_comes_back() {
    // The `/…` suffix is outside the rhythm, so a reader that only asks "how often" must get an
    // answer. Answering `None` here reads as "this stamp has no repeater", which is how a caller
    // picks the wrong planning field to write back.
    let fixture = TempGraph::new("task-repeater-rhythm");
    fixture.write(
        "pages/work.md",
        "- TODO warns ahead\n  DEADLINE: <2026-08-13 Thu 09:00 +1m/3d>\n",
    );
    let mut graph = fixture.open();
    let context = QueryContext::new(JournalDate::new(2026, 8, 13).expect("date"), 10);
    let result = graph
        .query("(task TODO)", &context)
        .expect("query tasks")
        .into_value();
    let QueryOutcome::Blocks(blocks) = result.outcome() else {
        panic!("expected blocks")
    };
    let stamp = blocks[0]
        .planning(PlanningKind::Deadline)
        .expect("deadline stamp");

    assert_eq!(stamp.repeater(), Some("+1m/3d"), "the token as written");
    assert_eq!(
        stamp.repetition(),
        None,
        "the whole token is still outside the structured value"
    );
    let rhythm = stamp.rhythm().expect("a rhythm, despite the suffix");
    assert_eq!(
        Some(rhythm.spelling().as_str()),
        Some("+1m"),
        "the rhythm drops only the warning"
    );
}

#[test]
fn a_written_repeater_reads_back_as_its_own_parts() {
    let fixture = TempGraph::new("task-repeater-read");
    fixture.write(
        "pages/work.md",
        concat!(
            "- TODO weekly\n  SCHEDULED: <2026-08-13 Thu 09:30 .+2w>\n",
            "- TODO twice a day\n  SCHEDULED: <2026-08-13 Thu ++2d>\n",
            "- TODO plain\n  SCHEDULED: <2026-08-13 Thu>\n",
        ),
    );
    let mut graph = fixture.open();
    let context = QueryContext::new(JournalDate::new(2026, 8, 13).expect("date"), 10);
    let blocks = |graph: &mut Graph, context: &QueryContext| {
        let result = graph
            .query("(task TODO)", context)
            .expect("query tasks")
            .into_value();
        let QueryOutcome::Blocks(blocks) = result.outcome() else {
            panic!("expected blocks")
        };
        blocks.to_vec()
    };
    let blocks = blocks(&mut graph, &context);
    let repetition = |index: usize| {
        blocks[index]
            .planning(PlanningKind::Scheduled)
            .expect("stamp")
            .repetition()
    };
    assert_eq!(
        repetition(0),
        Repetition::new(Cadence::UntilFuture, 2, RepeatUnit::Week)
    );
    assert_eq!(
        repetition(1),
        Repetition::new(Cadence::IfDue, 2, RepeatUnit::Day)
    );
    assert_eq!(repetition(2), None);
    // The written spelling stays available beside the parsed value.
    assert_eq!(
        blocks[0]
            .planning(PlanningKind::Scheduled)
            .expect("stamp")
            .repeater(),
        Some(".+2w")
    );
    for block in blocks.iter().take(3) {
        let stamp = block.planning(PlanningKind::Scheduled).expect("stamp");
        if let Some(repetition) = stamp.repetition() {
            assert_eq!(Some(repetition.spelling().as_str()), stamp.repeater());
        }
    }
}
