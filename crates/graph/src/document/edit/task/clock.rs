use super::{priority_line, Changes, ClockSettings};
use crate::document::edit::render::indent_of;
use crate::document::facts::{clock_entry, consume};
use crate::document::parser::{marker_content_start, trim_indent, Fence};
use crate::document::{BlockFacts, PageDocument};
use crate::domain::{JournalDate, PlanningKind, TaskMarker, TaskTime};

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
        let drawer = logbook_range(block);
        if close {
            if let Some(last) = drawer
                .as_ref()
                .filter(|range| !range.is_empty())
                .map(|range| range.end - 1)
            {
                let line = self.lines()[last].text();
                if let Some(entry) = clock_entry(line.trim()).filter(|entry| entry.end.is_none()) {
                    if let Some(duration) = clock_duration(entry.start, now, seconds) {
                        let end = line.trim_end().len();
                        let clock_end = now.stamp(seconds);
                        changes.replace(
                            last,
                            format!(
                                "{}--[{clock_end}] =>  {duration}{}",
                                &line[..end],
                                &line[end..]
                            ),
                        );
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
        } else if let Some(at) = self.new_logbook_line(block) {
            let line = self.lines()[block.own_span().start()].text();
            let column = if trim_indent(line) == "-" {
                line.len() + 1
            } else {
                marker_content_start(line).unwrap_or(line.len())
            };
            let indent = indent_of(&self.indent_unit(), column);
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
        if let Some(marker) = block.task_marker().filter(|_| block.priority().is_some()) {
            at = priority_line(block, marker) + 1;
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

fn logbook_range(block: &BlockFacts) -> Option<std::ops::Range<usize>> {
    let mut start = None;
    let mut fence = None;
    for (offset, line) in block.text().lines().enumerate() {
        if !consume(&mut fence, line) {
            continue;
        }
        let line = line.trim();
        let source = block.first_content_line() + offset;
        if line.eq_ignore_ascii_case(":LOGBOOK:") {
            start = Some(source + 1);
        } else if line.eq_ignore_ascii_case(":END:") {
            if let Some(start) = start {
                return Some(start..source);
            }
        }
    }
    None
}

fn clock_duration(start: &str, now: TaskTime, seconds: bool) -> Option<String> {
    let mut fields = start.split_ascii_whitespace();
    let day = JournalDate::parse_stored(fields.next()?)?;
    fields.next()?;
    let mut time = fields.next()?.split(':');
    let hour = time.next()?.parse().ok()?;
    let minute = time.next()?.parse().ok()?;
    let second = if seconds {
        time.next()?.parse().ok()?
    } else {
        0
    };
    if time.next().is_some() {
        return None;
    }
    let start = TaskTime::new(day, hour, minute, second)?;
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
