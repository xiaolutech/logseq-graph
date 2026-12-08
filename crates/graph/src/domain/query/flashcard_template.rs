//! Dynamic `<% … %>` expansion for Logseq cards queries.
//!
//! Logseq 0.10.9 resolves these templates immediately before parsing the simple query. The
//! expander is pure: its clock and current page come from [`CardsQueryContext`], while the graph
//! supplies journal titles through a callback after applying its freshness policy.

use interim::{parse_date_string, Dialect};
use jiff::{civil::date, tz::TimeZone};

use super::{JournalDate, QueryContext, QueryError};

/// Explicit values a dynamic cards template can read, beside the ordinary query limit and day.
///
/// Logseq reads the application clock and current page while expanding `<% … %>`. A library call
/// states both instead: the same macro and graph therefore produce the same query on every machine.
/// `current_page` is the page's original, mixed-case name. When it is absent, `<% current page %>`
/// falls back to today's journal, exactly as Logseq does outside a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardsQueryContext {
    query: QueryContext,
    minute_of_day: u16,
    current_page: Option<String>,
}

impl CardsQueryContext {
    /// Combine an ordinary query context with the local wall-clock time used by `<% time %>` and
    /// relative natural-language dates. Invalid hours or minutes return `None`.
    pub fn new(query: QueryContext, hour: u8, minute: u8) -> Option<Self> {
        (hour < 24 && minute < 60).then(|| Self {
            query,
            minute_of_day: u16::from(hour) * 60 + u16::from(minute),
            current_page: None,
        })
    }

    /// Set the original page name returned by `<% current page %>`.
    pub fn with_current_page(mut self, page: impl Into<String>) -> Self {
        self.current_page = Some(page.into());
        self
    }

    /// The ordinary day-and-limit context used to execute the expanded query.
    pub fn query(&self) -> &QueryContext {
        &self.query
    }

    /// The day relative dates are measured from.
    pub fn today(&self) -> JournalDate {
        self.query.today()
    }

    /// The explicit local hour and minute, in 24-hour time.
    pub fn time(&self) -> (u8, u8) {
        (
            (self.minute_of_day / 60) as u8,
            (self.minute_of_day % 60) as u8,
        )
    }

    /// The original current-page name, or `None` to use today's journal.
    pub fn current_page(&self) -> Option<&str> {
        self.current_page.as_deref()
    }
}

pub(super) fn expand(
    body: &str,
    context: &CardsQueryContext,
    mut journal_title: impl FnMut(JournalDate) -> String,
) -> Result<String, QueryError> {
    let mut output = String::with_capacity(body.len());
    let mut cursor = 0;
    while let Some(relative_start) = body[cursor..].find("<%") {
        let start = cursor + relative_start;
        output.push_str(&body[cursor..start]);
        let content_start = start + 2;
        let Some((content_end, end)) = template_end(body, content_start) else {
            output.push_str("<%");
            cursor = content_start;
            continue;
        };
        let template = body[content_start..content_end].trim();
        output.push_str(&resolve(template, context, &mut journal_title)?);
        cursor = end;
    }
    output.push_str(&body[cursor..]);
    Ok(output)
}

/// The closing `%>` for one match of Logseq's `<%([^%].*?)%>` regular expression.
///
/// The first capture character may be a line terminator, but JavaScript's dot may not match one.
/// Returning no match for the whole opener (rather than consuming it) also leaves `<%%>` untouched.
fn template_end(body: &str, content_start: usize) -> Option<(usize, usize)> {
    let first = body[content_start..].chars().next()?;
    if first == '%' {
        return None;
    }
    let mut cursor = content_start + first.len_utf8();
    for character in body[cursor..].chars() {
        if matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            return None;
        }
        if character == '%' && body[cursor + 1..].starts_with('>') {
            return Some((cursor, cursor + 2));
        }
        cursor += character.len_utf8();
    }
    None
}

fn resolve(
    template: &str,
    context: &CardsQueryContext,
    journal_title: &mut impl FnMut(JournalDate) -> String,
) -> Result<String, QueryError> {
    if template.is_empty() {
        return Ok(String::new());
    }
    let folded = template.to_lowercase();
    match folded.as_str() {
        "today" => journal_reference(template, context.today(), 0, journal_title),
        "yesterday" => journal_reference(template, context.today(), -1, journal_title),
        "tomorrow" => journal_reference(template, context.today(), 1, journal_title),
        "time" => {
            let (hour, minute) = context.time();
            Ok(format!("{hour:02}:{minute:02}"))
        }
        "current page" => match context.current_page() {
            Some(page) => Ok(format!("[[{page}]]")),
            None => journal_reference(template, context.today(), 0, journal_title),
        },
        _ => match natural_language_day(template, context) {
            Some(day) => Ok(format!("[[{}]]", journal_title(day))),
            None => Ok(template.to_owned()),
        },
    }
}

fn journal_reference(
    operand: &str,
    today: JournalDate,
    offset: i64,
    journal_title: &mut impl FnMut(JournalDate) -> String,
) -> Result<String, QueryError> {
    let day = today
        .checked_add_days(offset)
        .ok_or_else(|| QueryError::UnresolvedDate {
            operand: operand.to_owned(),
            detail: "the expanded day is outside the four-digit journal calendar".to_owned(),
        })?;
    Ok(format!("[[{}]]", journal_title(day)))
}

/// Parse an English natural-language date, using `interim` for the grammar and a small
/// compatibility layer for chrono-node's different defaults.
///
/// In particular, chrono-node requires `in` or `from now` for a bare future interval, interprets
/// `next Friday` as the Friday after the upcoming one, and advances a month name without a year
/// when that month has already passed. It does not use the reference time to reject a day earlier
/// in the same month. UTC is only a fixed arithmetic zone for the explicit civil date and time;
/// no system timezone is read, matching the upstream template's deliberate timezone limitation.
fn natural_language_day(template: &str, context: &CardsQueryContext) -> Option<JournalDate> {
    let folded = template.to_lowercase();
    let today = context.today();
    match folded.as_str() {
        "next week" => return today.checked_add_days(7),
        "last week" => return today.checked_add_days(-7),
        "next month" => return today.checked_add_months(1),
        "last month" => return today.checked_add_months(-1),
        "next year" => return today.checked_add_months(12),
        "last year" => return today.checked_add_months(-12),
        _ => {}
    }

    let mut normalized = template;
    let mut future_interval = false;
    if let Some(rest) = strip_prefix_word(normalized, "in") {
        normalized = rest.trim_start();
        future_interval = true;
    }
    if let Some(rest) = strip_suffix_word(normalized, "from now") {
        normalized = rest.trim_end();
        future_interval = true;
    }
    if let Some(rest) = strip_prefix_word(normalized, "this") {
        normalized = rest.trim_start();
    }
    let folded_normalized = normalized.to_lowercase();
    if !future_interval
        && !folded_normalized.ends_with(" ago")
        && is_bare_interval(&folded_normalized)
    {
        return None;
    }

    let (hour, minute) = context.time();
    let now = date(
        i16::try_from(today.year()).ok()?,
        i8::try_from(today.month()).ok()?,
        i8::try_from(today.day()).ok()?,
    )
    .at(i8::try_from(hour).ok()?, i8::try_from(minute).ok()?, 0, 0)
    .to_zoned_datetime(TimeZone::UTC)
    .ok()?;
    let dialect = if contains_weekday(&folded_normalized) {
        Dialect::Uk
    } else {
        Dialect::Us
    };
    let parsed = parse_date_string(normalized, now, dialect).ok()?;
    let mut day = JournalDate::new(
        i64::from(parsed.year()),
        parsed.month() as u32,
        parsed.day() as u32,
    )?;

    if !has_explicit_year(normalized) {
        if folded_normalized.starts_with("last ") {
            if day.year() < today.year() && day.month() <= today.month() {
                day = day.checked_add_months(12)?;
            }
        } else if !folded_normalized.ends_with(" ago")
            && day.year() == today.year()
            && day.month() < today.month()
        {
            day = day.checked_add_months(12)?;
        }
    }
    Some(day)
}

fn strip_prefix_word<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = text.get(prefix.len()..)?;
    text.get(..prefix.len())?
        .eq_ignore_ascii_case(prefix)
        .then_some(rest)
        .filter(|rest| rest.starts_with(char::is_whitespace))
}

fn strip_suffix_word<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let start = text.len().checked_sub(suffix.len())?;
    text.get(start..)?
        .eq_ignore_ascii_case(suffix)
        .then(|| text.get(..start))
        .flatten()
        .filter(|rest| rest.ends_with(char::is_whitespace))
}

fn is_bare_interval(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let Some(number) = words.next() else {
        return false;
    };
    let split = number
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(number.len());
    if split == 0 || !number[..split].bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let attached_unit = &number[split..];
    let unit = if attached_unit.is_empty() {
        words.next().unwrap_or_default()
    } else {
        attached_unit
    };
    matches!(
        unit.trim_end_matches('s'),
        "day" | "d" | "week" | "w" | "hour" | "h" | "minute" | "min" | "month" | "year" | "y"
    )
}

fn contains_weekday(text: &str) -> bool {
    [
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "mon",
        "tue",
        "wed",
        "thu",
        "fri",
        "sat",
        "sun",
    ]
    .iter()
    .any(|weekday| {
        text.split(|character: char| !character.is_ascii_alphabetic())
            .any(|word| word == *weekday)
    })
}

fn has_explicit_year(text: &str) -> bool {
    let numeric_date = |separator: char| {
        text.split_whitespace().any(|word| {
            let mut parts = word.split(separator);
            parts.next().is_some_and(|part| {
                !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
            }) && parts.next().is_some_and(|part| {
                !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
            }) && parts.next().is_some_and(|part| {
                !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
    };
    text.split(|character: char| !character.is_ascii_digit())
        .any(|digits| digits.len() == 4)
        || numeric_date('/')
        || numeric_date('-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{QueryContext, QueryExpr};

    fn context() -> CardsQueryContext {
        CardsQueryContext::new(
            QueryContext::new(JournalDate::new(2026, 12, 8).expect("day"), 20),
            21,
            40,
        )
        .expect("time")
    }

    fn expanded(body: &str) -> String {
        expand(body, &context(), |day| day.to_string()).expect("expand")
    }

    fn expression(body: &str) -> QueryExpr {
        crate::domain::FlashcardQuery::parse_with(body, &context(), |day| day.to_string())
            .expect("expanded query")
            .expression()
            .clone()
    }

    #[test]
    fn built_ins_trim_and_fold_case_without_reading_a_clock() {
        assert_eq!(expanded("<% ToDaY %>"), "[[2026-12-08]]");
        assert_eq!(expanded("<% yesterday %>"), "[[2026-12-07]]");
        assert_eq!(expanded("<% tomorrow %>"), "[[2026-12-09]]");
        assert_eq!(expanded("<% time %>"), "21:40");
        assert_eq!(expanded("before <% %> after"), "before  after");
    }

    #[test]
    fn current_page_uses_its_original_name_or_todays_journal() {
        let context = context().with_current_page("Mixed Case/Page");
        assert_eq!(
            expand("<% CURRENT PAGE %>", &context, |day| day.to_string()).expect("expand"),
            "[[Mixed Case/Page]]"
        );
        assert_eq!(expanded("<% current page %>"), "[[2026-12-08]]");
    }

    #[test]
    fn multiple_templates_are_replaced_once_and_unmatched_text_is_preserved() {
        assert_eq!(
            expanded("<% today %> / <% time %> / <% not a date %>"),
            "[[2026-12-08]] / 21:40 / not a date"
        );
        assert_eq!(expanded("a <% today"), "a <% today");
        assert_eq!(expanded("<%%>"), "<%%>");
        assert_eq!(expanded("<% today\n tomorrow %>"), "<% today\n tomorrow %>");
        assert_eq!(expanded("<%\n%>"), "");
        assert_eq!(expanded("<% current page %>"), "[[2026-12-08]]");
    }

    #[test]
    fn dates_cross_month_and_year_boundaries_from_the_explicit_context() {
        let context = CardsQueryContext::new(
            QueryContext::new(JournalDate::new(2026, 12, 31).expect("day"), 20),
            23,
            30,
        )
        .expect("time");
        assert_eq!(
            expand(
                "<% yesterday %>|<% tomorrow %>|<% in 3 hours %>",
                &context,
                |day| { day.to_string() }
            )
            .expect("expand"),
            "[[2026-12-30]]|[[2027-01-01]]|[[2027-01-01]]"
        );
    }

    #[test]
    fn natural_dates_follow_the_pinned_chrono_node_examples() {
        for (template, expected) in [
            ("next Friday", "[[2026-12-18]]"),
            ("friday", "[[2026-12-11]]"),
            ("this Friday", "[[2026-12-11]]"),
            ("in 3 days", "[[2026-12-11]]"),
            ("2 days from now", "[[2026-12-10]]"),
            ("2 days ago", "[[2026-12-06]]"),
            ("January 2", "[[2027-01-02]]"),
            ("December 1", "[[2026-12-01]]"),
            ("last December 1", "[[2026-12-01]]"),
            ("12/11/2026", "[[2026-12-11]]"),
            ("next month", "[[2027-01-08]]"),
            ("3 days", "3 days"),
            ("3 hours", "3 hours"),
            ("not a date", "not a date"),
        ] {
            assert_eq!(
                expanded(&format!("<% {template} %>")),
                expected,
                "{template}"
            );
        }
    }

    #[test]
    fn expansion_precedes_the_ordinary_cards_query_parser() {
        assert_eq!(
            expression("(page <% current page %>)"),
            QueryExpr::And(vec![
                QueryExpr::Flashcard,
                QueryExpr::Page("2026-12-08".to_owned()),
            ])
        );
        assert_eq!(expression("<% %>"), QueryExpr::Flashcard);
        assert_eq!(
            expression("<% not a date %>"),
            QueryExpr::And(vec![
                QueryExpr::Flashcard,
                QueryExpr::PageRef("not a date".to_owned()),
            ])
        );
    }

    #[test]
    fn invalid_clock_values_are_rejected_by_the_context() {
        let query = QueryContext::new(JournalDate::new(2026, 12, 8).expect("day"), 20);
        assert!(CardsQueryContext::new(query, 24, 0).is_none());
        assert!(CardsQueryContext::new(query, 23, 60).is_none());
    }
}
