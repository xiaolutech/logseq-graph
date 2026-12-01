use jiff::{civil::DateTime, tz::TimeZone, SignedDuration, Timestamp};

use crate::document::TaskTimestamp;
use crate::domain::{JournalDate, TaskTime};

pub(super) fn advance(raw: &str, timestamp: TaskTimestamp<'_>, now: TaskTime) -> Option<String> {
    let repeater = timestamp.repeater()?;
    let (kind, interval) = if let Some(interval) = repeater.strip_prefix(".+") {
        (".+", interval)
    } else if let Some(interval) = repeater.strip_prefix("++") {
        ("++", interval)
    } else {
        ("+", repeater.strip_prefix('+')?)
    };
    let (count, unit) = interval.split_at(interval.len().checked_sub(1)?);
    let count = count.parse::<i64>().ok()?;
    let day = timestamp.day();
    let day = JournalDate::new(i64::from(day / 10000), day / 100 % 100, day % 100)?;
    let (hour, minute) = timestamp.time().unwrap_or_default();
    let start = TaskTime::new(day, hour, minute, 0)?;
    let add = |time: TaskTime, count: i64| -> Option<TaskTime> {
        let day = match unit {
            "d" => time.day.checked_add_days(count)?,
            "w" => time.day.checked_add_days(count.checked_mul(7)?)?,
            "m" => time.day.checked_add_months(count)?,
            "y" => time.day.checked_add_months(count.checked_mul(12)?)?,
            _ => return None,
        };
        TaskTime::new(day, time.hour, time.minute, 0)
    };
    let next = if unit == "h" {
        advance_hours(start, now, kind, count)?
    } else {
        match kind {
            "++" if start > now => start,
            ".+" => {
                if count == 0 {
                    return None;
                }
                if let Some(seconds) = match unit {
                    "d" => Some(86_400),
                    "w" => Some(604_800),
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
    let text = |time: TaskTime| {
        let stamp = if timestamp.time().is_some() {
            time.stamp(false)
        } else {
            time.date_stamp()
        };
        format!("{stamp} {kind}{count}{unit}")
    };
    Some(raw.replace(&text(start), &text(next)))
}

fn advance_hours(start: TaskTime, now: TaskTime, kind: &str, count: i64) -> Option<TaskTime> {
    let zone = TimeZone::system();
    let start_instant = timestamp(start, &zone)?;
    let seconds = count.checked_mul(3600)?;
    let steps = match kind {
        "++" if start_instant > timestamp(now, &zone)? => return Some(start),
        ".+" => {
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
