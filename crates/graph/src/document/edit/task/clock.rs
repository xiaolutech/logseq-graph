use super::{Changes, ClockSettings};
use crate::document::edit::render::indent_to_column;
use crate::document::facts::{parse_logbook_entry, LogbookEntry};
use crate::document::parser::{marker_content_start, trim_indent, Fence};
use crate::document::{BlockFacts, PageDocument};
use crate::domain::{PlanningKind, TaskMarker, TaskTime};

impl PageDocument {
    pub(super) fn change_task_clock(
        &self,
        block: &BlockFacts,
        before: Option<TaskMarker>,
        after: TaskMarker,
        repeated: bool,
        (now, tracking, seconds): ClockSettings,
        changes: &mut Changes,
    ) {
        use TaskMarker::{Doing, Done, Later, Now, Todo};
        let (open, close) = if repeated {
            (false, true)
        } else if tracking {
            (
                matches!(
                    (before, after),
                    (None, Doing | Now) | (Some(Todo), Doing) | (Some(Later), Now)
                ),
                matches!(
                    (before, after),
                    (Some(Doing), Todo | Done) | (Some(Now), Later | Done)
                ),
            )
        } else {
            (false, false)
        };
        if !open && !close {
            return;
        }
        let drawer = block.first_logbook();
        if close {
            if let Some(last) = drawer
                .as_ref()
                .filter(|range| !range.is_empty())
                .map(|range| range.end - 1)
            {
                let line = self.lines()[last].text();
                if let Some(LogbookEntry::Clock(clock)) = parse_logbook_entry(line) {
                    if let Some(duration) = (clock.entry.end.is_none() && clock.seconds == seconds)
                        .then(|| clock_duration(clock.started, now, seconds))
                        .flatten()
                    {
                        let clock_end = now.stamp(seconds);
                        let mut edited = line.to_owned();
                        edited.insert_str(
                            clock.start_end,
                            &format!("--[{clock_end}] =>  {duration}"),
                        );
                        changes.replace(last, edited);
                    }
                }
            }
        }
        let entry = if repeated {
            let Some(before) = before else { return };
            format!("* State \"DONE\" from \"{before}\" [{}]", now.stamp(false))
        } else if open {
            format!("CLOCK: [{}]", now.stamp(seconds))
        } else {
            return;
        };
        if let Some(range) = drawer {
            let line = self.lines()[range.end].text();
            let indent = &line[..line.len() - trim_indent(line).len()];
            changes.insert(range.end, vec![format!("{indent}{entry}")]);
            return;
        }
        // A drawer with no `:END:` is not a drawer: Logseq's `insert-drawer` looks for the end
        // line, finds none and returns the body unchanged, so the entry is dropped rather than
        // opening a second drawer underneath the malformed one. The stamp still advances.
        if block.unclosed_logbook() {
            return;
        }
        if let Some(at) = self.new_logbook_line(block) {
            let line = self.lines()[block.own_span().start()].text();
            let column = if trim_indent(line) == "-" {
                line.len() + 1
            } else {
                marker_content_start(line).unwrap_or(line.len())
            };
            let indent = indent_to_column(line, column);
            changes.insert(
                at,
                vec![
                    format!("{indent}:LOGBOOK:"),
                    format!("{indent}{entry}"),
                    format!("{indent}:END:"),
                ],
            );
        }
    }

    fn new_logbook_line(&self, block: &BlockFacts) -> Option<usize> {
        let title = block.first_content_line();
        let end = block.own_span().end();
        let mut at = title + 1;
        if let Some(priority) = block
            .priority_source(self)
            .filter(|_| block.task_marker().is_some())
        {
            at = priority.line + 1;
        }
        if let Some(fence) = block
            .text()
            .lines()
            .next()
            .and_then(|line| Fence::open(trim_indent(line)))
        {
            let close =
                (at..end).find(|&line| fence.closes(trim_indent(self.lines()[line].text())))?;
            at = close + 1;
        }
        while at < end
            && (block
                .properties()
                .iter()
                .any(|property| property.line() == at)
                || [PlanningKind::Scheduled, PlanningKind::Deadline]
                    .into_iter()
                    .any(|kind| {
                        block
                            .timestamp_source(kind)
                            .is_some_and(|stamp| stamp.line == at)
                    }))
        {
            at += 1;
        }
        Some(at)
    }
}

fn clock_duration(start: TaskTime, now: TaskTime, seconds: bool) -> Option<String> {
    let elapsed = now.seconds_since_epoch() - start.seconds_since_epoch();
    if elapsed < 0 {
        return None;
    }
    let mut duration = format!("{:02}:{:02}", elapsed / 3600, elapsed / 60 % 60);
    if seconds {
        duration.push_str(&format!(":{:02}", elapsed % 60));
    }
    Some(duration)
}
