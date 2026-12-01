mod inline;

use std::ops::Range;

use super::super::parser::marker_content_start;
use super::{consume, trim_indent, Property};
use crate::document::SourceLine;
use crate::domain::{JournalDate, PlanningKind};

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

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoredTimestamp {
    day: u32,
    time: Option<(u8, u8)>,
    repeater: Option<Box<str>>,
    source: TimestampSource,
}

impl StoredTimestamp {
    fn new(timestamp: TaskTimestamp<'_>, source: TimestampSource) -> Self {
        Self {
            day: timestamp.day,
            time: timestamp.time,
            repeater: timestamp.repeater.map(Box::from),
            source,
        }
    }

    fn borrow(&self) -> TaskTimestamp<'_> {
        TaskTimestamp {
            day: self.day,
            time: self.time,
            repeater: self.repeater.as_deref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::document) struct TimestampSource {
    pub(in crate::document) line: usize,
    pub(in crate::document) bytes: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StoredTimestamps {
    scheduled: Option<StoredTimestamp>,
    deadline: Option<StoredTimestamp>,
}

impl StoredTimestamps {
    pub(super) fn borrow(&self) -> BlockTimestamps<'_> {
        BlockTimestamps {
            scheduled: self.scheduled.as_ref().map(StoredTimestamp::borrow),
            deadline: self.deadline.as_ref().map(StoredTimestamp::borrow),
        }
    }

    pub(super) fn source(&self, kind: PlanningKind) -> Option<&TimestampSource> {
        match kind {
            PlanningKind::Scheduled => self.scheduled.as_ref(),
            PlanningKind::Deadline => self.deadline.as_ref(),
        }
        .map(|stamp| &stamp.source)
    }
}

struct ParagraphLine {
    offset: usize,
    line: usize,
    column: usize,
}

pub(super) fn extract(
    text: &str,
    lines: &[SourceLine],
    own_start: usize,
    properties: &[Property],
) -> Option<Box<StoredTimestamps>> {
    if lines.len() < 2 || !may_have_planning(text) {
        return None;
    }
    let mut fence = None;
    if let Some(head) = lines.first().map(SourceLine::text) {
        if let Some(start) = marker_content_start(head) {
            consume(&mut fence, &head[start..]);
        }
    }
    let mut properties = properties
        .iter()
        .filter(|property| property.line() > own_start)
        .peekable();
    let mut paragraph = String::new();
    let mut locations = Vec::new();
    for (offset, line) in lines.iter().enumerate().skip(1) {
        let line = line.text();
        let is_property = properties
            .next_if(|property| property.line() == own_start + offset)
            .is_some();
        let visible = consume(&mut fence, line);
        let trimmed = trim_indent(line);
        let html = inline::html_len(trimmed);
        if !visible || is_property || paragraph_boundary(trimmed) || html.is_some() {
            if let Some(facts) = inline::paragraph_timestamps(&paragraph) {
                return store(facts, &locations);
            }
            paragraph.clear();
            locations.clear();
            if visible && !is_property {
                if let Some(html) = html {
                    let tail = &trimmed[html..];
                    if !tail.trim().is_empty() {
                        locations.push(ParagraphLine {
                            offset: paragraph.len(),
                            line: own_start + offset,
                            column: line.len() - tail.len(),
                        });
                        paragraph.push_str(tail);
                        paragraph.push('\n');
                    }
                }
            }
        } else {
            locations.push(ParagraphLine {
                offset: paragraph.len(),
                line: own_start + offset,
                column: 0,
            });
            paragraph.push_str(line);
            paragraph.push('\n');
        }
    }
    inline::paragraph_timestamps(&paragraph).and_then(|facts| store(facts, &locations))
}

pub(super) fn may_have_planning(text: &str) -> bool {
    text.match_indices(':').any(|(offset, _)| {
        ["scheduled", "deadline"].iter().any(|label| {
            text.get(offset.saturating_sub(label.len())..offset)
                .is_some_and(|word| word.eq_ignore_ascii_case(label))
        })
    })
}

fn paragraph_boundary(line: &str) -> bool {
    let trimmed = line.trim_end();
    trimmed.starts_with('>')
        || ["* ", "+ "]
            .iter()
            .any(|prefix| trimmed.starts_with(prefix))
        || (trimmed.len() >= 3
            && ['-', '*', '_'].iter().any(|marker| {
                trimmed.starts_with(*marker) && trimmed.chars().all(|c| c == *marker || c == ' ')
            }))
}

fn store(
    facts: inline::ParagraphTimestamps<'_>,
    locations: &[ParagraphLine],
) -> Option<Box<StoredTimestamps>> {
    if facts.scheduled.is_none() && facts.deadline.is_none() {
        return None;
    }
    let locate = |(stamp, bytes): (TaskTimestamp<'_>, Range<usize>)| {
        let location = locations
            .iter()
            .rev()
            .find(|location| location.offset <= bytes.start)?;
        let start = location.column + (bytes.start - location.offset);
        let end = location.column + (bytes.end - location.offset);
        Some(StoredTimestamp::new(
            stamp,
            TimestampSource {
                line: location.line,
                bytes: start..end,
            },
        ))
    };
    Some(Box::new(StoredTimestamps {
        scheduled: facts.scheduled.and_then(locate),
        deadline: facts.deadline.and_then(locate),
    }))
}

pub(super) fn read_planning_value(text: &str) -> Option<TaskTimestamp<'_>> {
    let (body, tail) = delimited_stamp(text)?;
    if !tail.is_empty() || body.contains(['\n', '\r', '<', '>', '[', ']']) {
        return None;
    }
    let mut has_time = false;
    let mut has_repeater = false;
    for token in body.split_ascii_whitespace().skip(2) {
        if !has_time && !has_repeater && valid_time_token(token) {
            has_time = true;
        } else if !has_repeater && parse_repeater(token).is_some() {
            has_repeater = true;
        } else {
            return None;
        }
    }
    parse_timestamp(body)?
}

fn valid_time_token(token: &str) -> bool {
    token.split_once('-').map_or_else(
        || parse_time(token).is_some(),
        |(start, end)| {
            !end.contains('-') && parse_time(start).is_some() && parse_time(end).is_some()
        },
    )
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
