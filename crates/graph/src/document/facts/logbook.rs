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

/// A LOGBOOK clock with parsed local times and its original text fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StructuredClockEntry<'a> {
    /// Local start time. Minute-precision timestamps have zero seconds.
    pub start: TaskTime,
    /// Local end time, or `None` for a running clock.
    pub end: Option<TaskTime>,
    /// End minus start in whole seconds of local civil time, without a time zone.
    /// `None` for running clocks or when the written end precedes the start.
    pub duration_seconds: Option<u64>,
    /// Timestamps and optional duration as written in the drawer.
    pub written: ClockEntry<'a>,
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

    /// Read structured LOGBOOK clocks in source order, without aggregating them.
    ///
    /// This reads the same entries as [`Self::clock_entries`]. The computed duration does not
    /// depend on the optional text after `=>`.
    pub fn structured_clock_entries(&self) -> Vec<StructuredClockEntry<'_>> {
        self.logbook_entries()
            .filter_map(|entry| match entry {
                LogbookEntry::Clock(clock) => Some(StructuredClockEntry {
                    start: clock.started,
                    end: clock.ended,
                    duration_seconds: clock.ended.and_then(|end| {
                        u64::try_from(
                            end.seconds_since_epoch() - clock.started.seconds_since_epoch(),
                        )
                        .ok()
                    }),
                    written: clock.entry,
                }),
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

    /// Whether the block ends inside a `:LOGBOOK:` that no `:END:` closes.
    ///
    /// A half-written drawer is not a drawer to Logseq either: its `insert-drawer` looks for the
    /// end line, finds none, and hands the body back unchanged. So a write must not open a second
    /// drawer underneath the malformed one; it has nowhere to put the entry until a person repairs
    /// the drawer.
    pub(in crate::document) fn unclosed_logbook(&self) -> bool {
        let mut open = false;
        for (_, line) in VisibleLines::new(self.text().lines().enumerate()) {
            let line = line.trim();
            if line.eq_ignore_ascii_case(":LOGBOOK:") {
                open = true;
            } else if line.eq_ignore_ascii_case(":END:") {
                open = false;
            }
        }
        open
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
    ended: Option<TaskTime>,
    pub(in crate::document) start_end: usize,
    pub(in crate::document) seconds: bool,
}

fn parse_clock_entry(text: &str, line_len: usize) -> Option<ParsedClock<'_>> {
    let (start, started, seconds, tail) = clock_stamp(text.trim_start())?;
    let start_end = line_len - tail.len();
    let (end, ended, duration) = if tail.trim().is_empty() {
        (None, None, None)
    } else {
        let (end, ended, _, tail) =
            clock_stamp(tail.trim_start().strip_prefix("--")?.trim_start())?;
        let duration = if tail.trim().is_empty() {
            None
        } else {
            let duration = tail.trim_start().strip_prefix("=>")?.trim();
            (!duration.is_empty()).then_some(duration)
        };
        (Some(end), Some(ended), duration)
    };
    Some(ParsedClock {
        entry: ClockEntry {
            start,
            end,
            duration,
        },
        started,
        ended,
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
