use jiff::{civil::DateTime, tz::TimeZone, SignedDuration, Timestamp};

use crate::document::facts::{Cadence, PlanningFields, RepeatUnit, Repetition};
use crate::document::TaskTimestamp;
use crate::domain::{JournalDate, TaskTime};

pub(super) fn advance<'a>(
    raw: &str,
    fields: &PlanningFields,
    timestamp: TaskTimestamp<'a>,
    now: TaskTime,
) -> Option<(String, TaskTimestamp<'a>)> {
    let &Repetition {
        cadence,
        count,
        unit,
        ..
    } = fields.repetition.as_ref()?;
    let day = timestamp.day();
    let day = JournalDate::new(i64::from(day / 10000), day / 100 % 100, day % 100)?;
    let (hour, minute) = timestamp.time().unwrap_or_default();
    let start = TaskTime::new(day, hour, minute, 0)?;
    let add = |time: TaskTime, count: i64| -> Option<TaskTime> {
        let day = match unit {
            RepeatUnit::Day => time.day.checked_add_days(count)?,
            RepeatUnit::Week => time.day.checked_add_days(count.checked_mul(7)?)?,
            RepeatUnit::Month => time.day.checked_add_months(count)?,
            RepeatUnit::Year => time.day.checked_add_months(count.checked_mul(12)?)?,
            RepeatUnit::Hour => return None,
        };
        TaskTime::new(day, time.hour, time.minute, 0)
    };
    let next = if unit == RepeatUnit::Hour {
        advance_hours(start, now, cadence, count)?
    } else {
        match cadence {
            Cadence::IfDue if start > now => start,
            Cadence::UntilFuture => {
                if count == 0 {
                    return None;
                }
                if let Some(seconds) = match unit {
                    RepeatUnit::Day => Some(86_400),
                    RepeatUnit::Week => Some(604_800),
                    _ => None,
                } {
                    let elapsed = now.seconds_since_epoch() - start.seconds_since_epoch();
                    let steps = (elapsed.div_euclid(count.checked_mul(seconds)?) + 1).max(1);
                    add(start, count.checked_mul(steps)?)?
                } else {
                    let mut next = add(start, count)?;
                    while next <= now {
                        next = add(next, count)?;
                    }
                    next
                }
            }
            _ => add(start, count)?,
        }
    };
    let mut edited = raw.to_owned();
    if let Some(time) = &fields.time {
        let minutes = |(hour, minute)| i32::from(hour) * 60 + i32::from(minute);
        let shift = minutes((next.hour, next.minute)) - minutes(time.value);
        if shift != 0 {
            if let Some(end) = &fields.end_time {
                let end_minute = (minutes(end.value) + shift).rem_euclid(1440);
                edited.replace_range(
                    end.bytes.clone(),
                    &format!("{:02}:{:02}", end_minute / 60, end_minute % 60),
                );
            }
            edited.replace_range(
                time.bytes.clone(),
                &format!("{:02}:{:02}", next.hour, next.minute),
            );
        }
    }
    if start.day != next.day {
        super::replace_planning_day(&mut edited, fields, next.day);
    }
    Some((edited, timestamp.at(next.day, next.hour, next.minute)))
}

fn advance_hours(start: TaskTime, now: TaskTime, cadence: Cadence, count: i64) -> Option<TaskTime> {
    let zone = TimeZone::system();
    let start_instant = timestamp(start, &zone)?;
    let seconds = count.checked_mul(3600)?;
    let steps = match cadence {
        Cadence::IfDue if start_instant > timestamp(now, &zone)? => return Some(start),
        Cadence::UntilFuture => {
            let elapsed = timestamp(now, &zone)?
                .duration_since(start_instant)
                .as_secs();
            (elapsed.checked_div_euclid(seconds)? + 1).max(1)
        }
        _ => 1,
    };
    let duration = SignedDuration::from_secs(seconds.checked_mul(steps)?);
    let next = start_instant
        .checked_add(duration)
        .ok()?
        .to_zoned_datetime(zone);
    let day = JournalDate::new(
        i64::from(next.year()),
        next.month() as u32,
        next.day() as u32,
    )?;
    TaskTime::new(day, next.hour() as u8, next.minute() as u8, 0)
}

fn timestamp(time: TaskTime, zone: &TimeZone) -> Option<Timestamp> {
    let civil = DateTime::new(
        time.day.year() as i16,
        time.day.month() as i8,
        time.day.day() as i8,
        time.hour as i8,
        time.minute as i8,
        time.second as i8,
        0,
    )
    .ok()?;
    Some(zone.to_zoned_datetime(civil).ok()?.timestamp())
}
