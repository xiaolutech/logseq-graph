mod inline;

use std::ops::Range;

use super::super::parser::marker_content_start;
use super::task_syntax::{delimited_stamp, planning, PlanningFields, PlanningStamp};
use super::{consume, trim_indent, Property};
use crate::document::SourceLine;
use crate::domain::{JournalDate, PlanningKind};

/// A calendar-validated planning timestamp, as written rather than advanced to a future date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskTimestamp<'a> {
    pub(super) day: u32,
    pub(super) time: Option<(u8, u8)>,
    pub(super) repeater: Option<&'a str>,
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

    /// The repeater parsed into its parts, or `None` when the stamp has none.
    ///
    /// The document layer already validated the token when it read the stamp, so a `None` here
    /// means a spelling this library would not have produced; a caller should fall back to
    /// [`Self::repeater`] rather than guess.
    pub fn repetition(self) -> Option<crate::domain::Repetition> {
        crate::domain::Repetition::parse(self.repeater?)
    }

    /// How often the stamp repeats, even when its token also warns ahead of time.
    ///
    /// A `/…` suffix (`+1m/3d`: monthly, warning three days early) is outside the rhythm, so
    /// [`Self::repetition`] refuses that token whole. A caller that only asks how often — to show
    /// it, or to decide which field owns it — must not read it as "no repeater", which is what
    /// [`Self::repeater`] answers.
    pub fn rhythm(self) -> Option<crate::domain::Repetition> {
        crate::domain::Repetition::parse_rhythm(self.repeater?)
    }

    pub(in crate::document) fn at(self, day: JournalDate, hour: u8, minute: u8) -> Self {
        Self {
            day: (day.year() as u32) * 10_000 + day.month() * 100 + day.day(),
            time: self.time.map(|_| (hour, minute)),
            ..self
        }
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
    pub(in crate::document) label_start: usize,
    pub(in crate::document) fields: PlanningFields,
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
    let locate = |(stamp, label_start, bytes): (PlanningStamp<'_>, usize, Range<usize>)| {
        let location = locations
            .iter()
            .rev()
            .find(|location| location.offset <= label_start)?;
        let start = location.column + (bytes.start - location.offset);
        let end = location.column + (bytes.end - location.offset);
        Some(StoredTimestamp::new(
            stamp.value,
            TimestampSource {
                line: location.line,
                bytes: start..end,
                label_start: location.column + (label_start - location.offset),
                fields: stamp.fields,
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
    Some(planning(body, true)??.value)
}
