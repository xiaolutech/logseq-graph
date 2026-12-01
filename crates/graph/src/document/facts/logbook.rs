use std::ops::Range;

use super::task_syntax::{clock_time, delimited_stamp};
use super::{consume, BlockFacts, VisibleLines};
use crate::domain::TaskTime;

/// One running or completed `CLOCK:` entry from a Markdown `:LOGBOOK:` drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockEntry<'a> {
    /// Written local start timestamp, without the square brackets.
    pub start: &'a str,
    /// Written local end timestamp, without the square brackets.
    pub end: Option<&'a str>,
    /// The duration as written after `=>`, not recalculated.
    pub duration: Option<&'a str>,
}

impl BlockFacts {
    /// Read open and closed clock entries in source order, excluding code, quotes and children.
    pub fn clock_entries(&self) -> Vec<ClockEntry<'_>> {
        self.logbook_entries()
            .filter_map(|entry| match entry {
                LogbookEntry::Clock(clock) => Some(clock.entry),
                _ => None,
            })
            .collect()
    }

    /// Read the local timestamps of `State "DONE"` entries in closed LOGBOOK drawers.
    /// Timestamps are returned without square brackets, in source order.
    pub fn completion_stamps(&self) -> Vec<&str> {
        self.logbook_entries()
            .filter_map(|entry| match entry {
                LogbookEntry::StateChange {
                    next: "DONE",
                    stamp,
                } => Some(stamp),
                _ => None,
            })
            .collect()
    }

    fn logbook_entries(&self) -> impl Iterator<Item = LogbookEntry<'_>> {
        drawers(self.text())
            .flat_map(|drawer| VisibleLines::new(drawer.lines.enumerate()))
            .filter_map(|(_, line)| parse_logbook_entry(line))
    }

    pub(in crate::document) fn first_logbook(&self) -> Option<Range<usize>> {
        let body = drawers(self.text()).next()?.body;
        let start = self.first_content_line();
        Some(start + body.start..start + body.end)
    }
}

struct Drawer<'a> {
    body: Range<usize>,
    lines: std::iter::Take<std::str::Lines<'a>>,
}

fn drawers(text: &str) -> impl Iterator<Item = Drawer<'_>> {
    let mut lines = text.lines();
    let mut index = 0;
    let mut fence = None;
    std::iter::from_fn(move || {
        let mut open = None;
        while let Some(line) = lines.next() {
            index += 1;
            if !consume(&mut fence, line) {
                continue;
            }
            let line = line.trim();
            if line.eq_ignore_ascii_case(":LOGBOOK:") {
                open = Some((index, lines.clone()));
            } else if line.eq_ignore_ascii_case(":END:") {
                if let Some((start, body)) = open {
                    let end = index - 1;
                    return Some(Drawer {
                        body: start..end,
                        lines: body.take(end - start),
                    });
                }
            }
        }
        None
    })
}

pub(in crate::document) enum LogbookEntry<'a> {
    Clock(ParsedClock<'a>),
    StateChange { next: &'a str, stamp: &'a str },
}

pub(in crate::document) fn parse_logbook_entry(line: &str) -> Option<LogbookEntry<'_>> {
    let text = line.trim_start();
    if let Some(tail) = text.strip_prefix("CLOCK:") {
        return parse_clock_entry(tail, line.len()).map(LogbookEntry::Clock);
    }
    let (next, tail) = text.strip_prefix("* State \"")?.split_once('"')?;
    let (previous, tail) = tail.strip_prefix(" from \"")?.split_once('"')?;
    let (stamp, _, _, tail) = clock_stamp(tail.trim_start())?;
    (!previous.is_empty() && tail.trim().is_empty())
        .then_some(LogbookEntry::StateChange { next, stamp })
}

pub(in crate::document) struct ParsedClock<'a> {
    pub(in crate::document) entry: ClockEntry<'a>,
    pub(in crate::document) started: TaskTime,
    pub(in crate::document) start_end: usize,
    pub(in crate::document) seconds: bool,
}

fn parse_clock_entry(text: &str, line_len: usize) -> Option<ParsedClock<'_>> {
    let (start, started, seconds, tail) = clock_stamp(text.trim_start())?;
    let start_end = line_len - tail.len();
    let (end, duration) = if tail.trim().is_empty() {
        (None, None)
    } else {
        let (end, _, _, tail) = clock_stamp(tail.trim_start().strip_prefix("--")?.trim_start())?;
        let duration = if tail.trim().is_empty() {
            None
        } else {
            let duration = tail.trim_start().strip_prefix("=>")?.trim();
            (!duration.is_empty()).then_some(duration)
        };
        (Some(end), duration)
    };
    Some(ParsedClock {
        entry: ClockEntry {
            start,
            end,
            duration,
        },
        started,
        start_end,
        seconds,
    })
}

fn clock_stamp(text: &str) -> Option<(&str, TaskTime, bool, &str)> {
    if !text.starts_with('[') {
        return None;
    }
    let (stamp, tail) = delimited_stamp(text)?;
    let (time, seconds) = clock_time(stamp)?;
    Some((stamp, time, seconds, tail))
}
