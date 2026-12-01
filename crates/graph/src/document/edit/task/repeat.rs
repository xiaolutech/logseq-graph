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
            "h" => return time.checked_add_hours(count),
            "d" => time.day.checked_add_days(count)?,
            "w" => time.day.checked_add_days(count.checked_mul(7)?)?,
            "m" => time.day.checked_add_months(count)?,
            "y" => time.day.checked_add_months(count.checked_mul(12)?)?,
            _ => return None,
        };
        TaskTime::new(day, time.hour, time.minute, 0)
    };
    let next = match kind {
        "++" if start > now => start,
        ".+" => {
            if count == 0 {
                return None;
            }
            if let Some(seconds) = match unit {
                "h" => Some(3600),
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
