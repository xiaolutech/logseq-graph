use super::JournalDate;

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// A local civil date and time used for task completion and clock entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TaskTime {
    pub(crate) day: JournalDate,
    pub(crate) hour: u8,
    pub(crate) minute: u8,
    pub(crate) second: u8,
}

impl TaskTime {
    /// Build a local time, returning `None` for invalid clock fields.
    pub const fn new(day: JournalDate, hour: u8, minute: u8, second: u8) -> Option<Self> {
        if hour < 24 && minute < 60 && second < 60 {
            Some(Self {
                day,
                hour,
                minute,
                second,
            })
        } else {
            None
        }
    }

    pub(crate) fn date_stamp(self) -> String {
        format!("{} {}", self.day, WEEKDAYS[self.day.weekday()])
    }

    pub(crate) fn stamp(self, seconds: bool) -> String {
        let mut stamp = format!("{} {:02}:{:02}", self.date_stamp(), self.hour, self.minute);
        if seconds {
            stamp.push_str(&format!(":{:02}", self.second));
        }
        stamp
    }

    pub(crate) fn seconds_since_epoch(self) -> i64 {
        self.day.days_since_epoch() * 86_400
            + i64::from(self.hour) * 3600
            + i64::from(self.minute) * 60
            + i64::from(self.second)
    }

    pub(crate) fn checked_add_hours(self, hours: i64) -> Option<Self> {
        let hour = i64::from(self.hour).checked_add(hours)?;
        Self::new(
            self.day.checked_add_days(hour.div_euclid(24))?,
            hour.rem_euclid(24) as u8,
            self.minute,
            self.second,
        )
    }
}
