use super::{consume, Property};
use crate::domain::JournalDate;

/// A calendar-validated planning timestamp, as written rather than advanced to a future date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskTimestamp<'a> {
    day: u32,
    time: Option<(u8, u8)>,
    repeater: Option<&'a str>,
}

impl<'a> TaskTimestamp<'a> {
    /// The written calendar day in Logseq's numeric YYYYMMDD representation.
    pub const fn day(self) -> u32 {
        self.day
    }

    /// The optional local hour and minute (start time for a range).
    pub const fn time(self) -> Option<(u8, u8)> {
        self.time
    }

    /// The repeater in its source spelling, including its prefix and unit (e.g. `.+1d`).
    pub const fn repeater(self) -> Option<&'a str> {
        self.repeater
    }
}

/// Independent scheduled and deadline facts from the block's planning paragraph.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlockTimestamps<'a> {
    /// The written scheduled timestamp, if present.
    pub scheduled: Option<TaskTimestamp<'a>>,
    /// The written deadline timestamp, if present.
    pub deadline: Option<TaskTimestamp<'a>>,
}

impl BlockTimestamps<'_> {
    /// Whether either planning timestamp has a repeater.
    pub fn repeated(self) -> bool {
        [self.scheduled, self.deadline]
            .into_iter()
            .flatten()
            .any(|timestamp| timestamp.repeater().is_some())
    }
}

pub(super) fn extract<'a>(
    text: &'a str,
    text_start: usize,
    own_start: usize,
    properties: &[Property],
) -> BlockTimestamps<'a> {
    let mut facts = BlockTimestamps::default();
    let mut fence = None;
    let mut properties = properties.iter().peekable();
    let mut at_paragraph_start = true;
    let mut in_planning = false;
    for (offset, line) in text.split('\n').enumerate() {
        let opaque = !consume(&mut fence, line);
        let property = properties
            .next_if(|property| property.line() == text_start + offset)
            .is_some();
        if offset == 0 && text_start == own_start {
            continue;
        }
        let line = line.trim_start_matches([' ', '\t']);
        if opaque || property || line.starts_with('>') {
            if in_planning {
                break;
            }
            at_paragraph_start = true;
        } else if !line.is_empty() {
            if in_planning || at_paragraph_start {
                in_planning |= parse_line(line, &mut facts);
            }
            at_paragraph_start = false;
        }
    }
    facts
}

fn parse_line<'a>(mut line: &'a str, facts: &mut BlockTimestamps<'a>) -> bool {
    let mut found = false;
    loop {
        let (slot, stamp) = if line.starts_with(['<', '[']) {
            (None, line)
        } else {
            let Some((label, tail)) = line.split_once(':') else {
                break;
            };
            let slot = if label.eq_ignore_ascii_case("scheduled") {
                Some(&mut facts.scheduled)
            } else if label.eq_ignore_ascii_case("deadline") {
                Some(&mut facts.deadline)
            } else if label.eq_ignore_ascii_case("closed") {
                None
            } else {
                break;
            };
            let stamp = tail.trim_start_matches([' ', '\t']);
            if stamp.len() == tail.len() {
                break;
            }
            (slot, stamp)
        };
        let Some((body, rest)) = delimited_stamp(stamp) else {
            break;
        };
        if let Some(timestamp) = parse_timestamp(body) {
            if let Some(slot) = slot {
                *slot = timestamp;
            }
            found = true;
        }
        line = rest.trim_start_matches([' ', '\t']);
    }
    found
}

fn delimited_stamp(text: &str) -> Option<(&str, &str)> {
    if let Some(body) = text.strip_prefix('<') {
        body.split_once('>')
    } else {
        text.strip_prefix('[')?.split_once(']')
    }
}

fn parse_timestamp(body: &str) -> Option<Option<TaskTimestamp<'_>>> {
    let mut parts = body.split_ascii_whitespace();
    let (year, rest) = parts.next()?.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let year = decimal(year, 4)?;
    let month = decimal(month, 2)?;
    let day = decimal(day, 2)?;
    let weekday = parts.next()?;
    if !weekday.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    if JournalDate::new(i64::from(year), month, day).is_none() {
        return Some(None);
    }

    let mut time = None;
    let mut repeater = None;
    for part in parts {
        if let Some(value) = parse_repeater(part) {
            repeater = Some(value);
        } else if let Some(value) = parse_time(part) {
            time = Some(value);
        }
    }

    Some(Some(TaskTimestamp {
        day: year * 10_000 + month * 100 + day,
        time,
        repeater,
    }))
}

fn parse_time(part: &str) -> Option<(u8, u8)> {
    let start = part.split_once('-').map_or(part, |(start, _)| start);
    let (hour, minute) = start.split_once(':')?;
    let (hour, minute) = (decimal(hour, 2)?, decimal(minute, 2)?);
    (hour < 24 && minute < 60).then_some((hour as u8, minute as u8))
}

fn parse_repeater(part: &str) -> Option<&str> {
    let token = part.split_once('/').map_or(part, |(token, _)| token);
    let interval = token
        .strip_prefix("++")
        .or_else(|| token.strip_prefix(".+"))
        .or_else(|| token.strip_prefix('+'))?;
    let (count, unit) = interval.split_at_checked(interval.len().checked_sub(1)?)?;
    decimal(count, 10)?;
    matches!(unit, "h" | "d" | "w" | "m" | "y").then_some(token)
}

fn decimal(digits: &str, max_width: usize) -> Option<u32> {
    if digits.len() > max_width || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}
