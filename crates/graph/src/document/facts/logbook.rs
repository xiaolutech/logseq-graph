use super::{consume, BlockFacts};
use crate::domain::JournalDate;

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
        self.logbook_entries(clock_entry)
    }

    /// Read the local timestamps of `State "DONE"` entries in closed LOGBOOK drawers.
    /// Timestamps are returned without square brackets, in source order.
    pub fn completion_stamps(&self) -> Vec<&str> {
        self.logbook_entries(completion_stamp)
    }

    fn logbook_entries<'a, T>(&'a self, parse: fn(&'a str) -> Option<T>) -> Vec<T> {
        let mut entries = Vec::new();
        let mut pending = Vec::new();
        let mut in_logbook = false;
        let mut fence = None;
        for line in self.text().lines() {
            if !consume(&mut fence, line) {
                continue;
            }
            let line = line.trim();
            if line.eq_ignore_ascii_case(":LOGBOOK:") {
                pending.clear();
                in_logbook = true;
            } else if line.eq_ignore_ascii_case(":END:") {
                if in_logbook {
                    entries.append(&mut pending);
                }
                in_logbook = false;
            } else if in_logbook {
                if let Some(entry) = parse(line) {
                    pending.push(entry);
                }
            }
        }
        entries
    }
}

fn completion_stamp(line: &str) -> Option<&str> {
    let (previous, tail) = line
        .strip_prefix("* State \"DONE\" from \"")?
        .split_once('"')?;
    let (stamp, tail) = clock_stamp(tail.trim_start())?;
    (!previous.is_empty() && tail.trim().is_empty()).then_some(stamp)
}

pub(in crate::document) fn clock_entry(line: &str) -> Option<ClockEntry<'_>> {
    let (start, tail) = clock_stamp(line.strip_prefix("CLOCK:")?.trim_start())?;
    if tail.trim().is_empty() {
        return Some(ClockEntry {
            start,
            end: None,
            duration: None,
        });
    }
    let (end, tail) = clock_stamp(tail.trim_start().strip_prefix("--")?.trim_start())?;
    let duration = if tail.trim().is_empty() {
        None
    } else {
        let duration = tail.trim_start().strip_prefix("=>")?.trim();
        (!duration.is_empty()).then_some(duration)
    };
    Some(ClockEntry {
        start,
        end: Some(end),
        duration,
    })
}

fn clock_stamp(text: &str) -> Option<(&str, &str)> {
    let (stamp, tail) = text.strip_prefix('[')?.split_once(']')?;
    let mut fields = stamp.split_ascii_whitespace();
    JournalDate::parse_stored(fields.next()?)?;
    let weekday = fields.next()?;
    let mut time = fields.next()?.split(':');
    let hour = time.next()?.parse::<u8>().ok()?;
    let minute = time.next()?.parse::<u8>().ok()?;
    let second = time
        .next()
        .map_or(Some(0), |part| part.parse::<u8>().ok())?;
    (weekday.bytes().all(|byte| byte.is_ascii_alphabetic())
        && hour < 24
        && minute < 60
        && second < 60
        && time.next().is_none()
        && fields.next().is_none())
    .then_some((stamp, tail))
}
