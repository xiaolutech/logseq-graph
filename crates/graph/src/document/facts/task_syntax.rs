use std::ops::Range;

use crate::domain::{JournalDate, TaskTime};

use super::TaskTimestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::document) enum Cadence {
    Once,
    IfDue,
    UntilFuture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::document) enum RepeatUnit {
    Hour,
    Day,
    Week,
    Month,
    Year,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::document) struct Repetition {
    pub(in crate::document) cadence: Cadence,
    pub(in crate::document) count: i64,
    pub(in crate::document) unit: RepeatUnit,
    bytes: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::document) struct TimeField {
    pub(in crate::document) bytes: Range<usize>,
    pub(in crate::document) value: (u8, u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::document) struct PlanningFields {
    pub(in crate::document) date: Range<usize>,
    pub(in crate::document) weekday: Range<usize>,
    pub(in crate::document) time: Option<TimeField>,
    pub(in crate::document) end_time: Option<TimeField>,
    pub(in crate::document) repetition: Option<Repetition>,
}

pub(super) struct PlanningStamp<'a> {
    pub(super) value: TaskTimestamp<'a>,
    pub(super) fields: PlanningFields,
}

struct Tokens<'a> {
    rest: &'a str,
    offset: usize,
}

impl<'a> Tokens<'a> {
    fn new(body: &'a str) -> Self {
        Self {
            rest: body,
            offset: 1,
        }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = (&'a str, Range<usize>);

    fn next(&mut self) -> Option<Self::Item> {
        let token = self
            .rest
            .trim_start_matches(|ch: char| ch.is_ascii_whitespace());
        let start = self.offset + self.rest.len() - token.len();
        let end = token
            .find(|ch: char| ch.is_ascii_whitespace())
            .unwrap_or(token.len());
        if end == 0 {
            return None;
        }
        self.rest = &token[end..];
        self.offset = start + end;
        Some((&token[..end], start..self.offset))
    }
}

pub(super) fn delimited_stamp(text: &str) -> Option<(&str, &str)> {
    if let Some(body) = text.strip_prefix('<') {
        body.split_once('>')
    } else {
        text.strip_prefix('[')?.split_once(']')
    }
}

struct DateFields<'a> {
    date: &'a str,
    date_bytes: Range<usize>,
    weekday_bytes: Range<usize>,
}

fn date_fields<'a>(tokens: &mut Tokens<'a>) -> Option<DateFields<'a>> {
    let (date, date_bytes) = tokens.next()?;
    let (weekday, weekday_bytes) = tokens.next()?;
    weekday
        .bytes()
        .all(|byte| byte.is_ascii_alphabetic())
        .then_some(DateFields {
            date,
            date_bytes,
            weekday_bytes,
        })
}

pub(super) fn planning(body: &str, strict: bool) -> Option<Option<PlanningStamp<'_>>> {
    let mut tokens = Tokens::new(body);
    let date = date_fields(&mut tokens)?;
    let (year, rest) = date.date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let year = decimal(year, 4)?;
    let month = decimal(month, 2)?;
    let day = decimal(day, 2)?;
    if JournalDate::new(i64::from(year), month, day).is_none() {
        return Some(None);
    }
    let mut fields = PlanningFields {
        date: date.date_bytes,
        weekday: date.weekday_bytes,
        time: None,
        end_time: None,
        repetition: None,
    };
    for (token, bytes) in tokens {
        if let Some(repetition) = parse_repeater(token, bytes.start) {
            if strict && fields.repetition.is_some() {
                return None;
            }
            fields.repetition = Some(repetition);
            continue;
        }
        let (start, end) = token
            .split_once('-')
            .map_or((token, None), |(start, end)| (start, Some(end)));
        let time = planning_time(start).map(|value| TimeField {
            bytes: bytes.start..bytes.start + start.len(),
            value,
        });
        let end_time = end.and_then(|end| {
            planning_time(end).map(|value| TimeField {
                bytes: bytes.end - end.len()..bytes.end,
                value,
            })
        });
        if strict
            && (fields.repetition.is_some()
                || fields.time.is_some()
                || time.is_none()
                || end.is_some() != end_time.is_some())
        {
            return None;
        }
        if time.is_some() {
            fields.time = time;
            fields.end_time = end_time;
        }
    }
    Some(Some(PlanningStamp {
        value: TaskTimestamp {
            day: year * 10_000 + month * 100 + day,
            time: fields.time.as_ref().map(|field| field.value),
            repeater: fields
                .repetition
                .as_ref()
                .map(|repeat| &body[repeat.bytes.start - 1..repeat.bytes.end - 1]),
        },
        fields,
    }))
}

fn planning_time(token: &str) -> Option<(u8, u8)> {
    let (hour, minute) = token.split_once(':')?;
    let (hour, minute) = (decimal(hour, 2)?, decimal(minute, 2)?);
    (hour < 24 && minute < 60).then_some((hour as u8, minute as u8))
}

fn parse_repeater(part: &str, start: usize) -> Option<Repetition> {
    let token = part.split_once('/').map_or(part, |(token, _)| token);
    let (cadence, interval) = [
        ("++", Cadence::IfDue),
        (".+", Cadence::UntilFuture),
        ("+", Cadence::Once),
    ]
    .into_iter()
    .find_map(|(prefix, cadence)| Some((cadence, token.strip_prefix(prefix)?)))?;
    let (count, unit) = interval.split_at_checked(interval.len().checked_sub(1)?)?;
    let count = i64::from(decimal(count, 10)?);
    let unit = match unit {
        "h" => RepeatUnit::Hour,
        "d" => RepeatUnit::Day,
        "w" => RepeatUnit::Week,
        "m" => RepeatUnit::Month,
        "y" => RepeatUnit::Year,
        _ => return None,
    };
    Some(Repetition {
        cadence,
        count,
        unit,
        bytes: start..start + token.len(),
    })
}

fn decimal(digits: &str, max_width: usize) -> Option<u32> {
    if digits.len() > max_width || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

pub(super) fn clock_time(body: &str) -> Option<(TaskTime, bool)> {
    let mut tokens = Tokens::new(body);
    let date = JournalDate::parse_stored(date_fields(&mut tokens)?.date)?;
    let mut time = tokens.next()?.0.split(':');
    let hour = time.next()?.parse().ok()?;
    let minute = time.next()?.parse().ok()?;
    let seconds = time.next();
    let second = seconds.map_or(Some(0), |part| part.parse().ok())?;
    if time.next().is_some() || tokens.next().is_some() {
        return None;
    }
    Some((
        TaskTime::new(date, hour, minute, second)?,
        seconds.is_some(),
    ))
}
