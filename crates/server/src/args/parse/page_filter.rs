use logseq_graph::domain::{
    DateBound, DateOperand, DateSelection, JournalDate, PageFilter, PageKind,
    PagePropertyDateFilter,
};

use super::super::arity::expect_no_arguments;
use super::super::{Command, UsageError, DEFAULT_PAGE_FILTER_LIMIT};

#[derive(Default)]
pub(super) struct PageFilterFlags {
    pub(super) kind: Option<PageKind>,
    pub(super) has_file: Option<bool>,
    pub(super) with_properties: Vec<String>,
    pub(super) without_properties: Vec<String>,
    pub(super) property_values: Vec<(String, String)>,
    pub(super) without_property_values: Vec<(String, String)>,
    pub(super) date_property: Option<String>,
    pub(super) date_selection: Option<DateSelection>,
    pub(super) date_min: Option<String>,
    pub(super) date_max: Option<String>,
    pub(super) date_after: Option<String>,
    pub(super) date_before: Option<String>,
}

impl PageFilterFlags {
    pub(super) fn reject_for(&self, command: &str) -> Result<(), UsageError> {
        for (option, present) in [
            ("--kind", self.kind.is_some()),
            ("--has-file", self.has_file.is_some()),
            ("--with-property", !self.with_properties.is_empty()),
            ("--without-property", !self.without_properties.is_empty()),
            ("--property-value", !self.property_values.is_empty()),
            (
                "--without-property-value",
                !self.without_property_values.is_empty(),
            ),
            ("--date-property", self.date_property.is_some()),
            ("--date-selection", self.date_selection.is_some()),
            ("--date-min", self.date_min.is_some()),
            ("--date-max", self.date_max.is_some()),
            ("--date-after", self.date_after.is_some()),
            ("--date-before", self.date_before.is_some()),
        ] {
            if present {
                return Err(UsageError::CommandNotForOption {
                    option,
                    command: command.to_owned(),
                });
            }
        }
        Ok(())
    }
}

pub(super) fn parse_property_value(
    option: &'static str,
    raw: &str,
) -> Result<(String, String), UsageError> {
    let (key, value) = raw
        .split_once('=')
        .ok_or_else(|| UsageError::InvalidValue {
            option,
            value: raw.to_owned(),
            expected: "<property>=<value>",
        })?;
    Ok((key.to_owned(), value.to_owned()))
}

pub(super) fn parse_kind(value: &str) -> Result<PageKind, UsageError> {
    match value {
        "page" => Ok(PageKind::Page),
        "journal" => Ok(PageKind::Journal),
        _ => Err(UsageError::InvalidValue {
            option: "--kind",
            value: value.to_owned(),
            expected: "page or journal",
        }),
    }
}

pub(super) fn parse_bool(option: &'static str, value: &str) -> Result<bool, UsageError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(UsageError::InvalidValue {
            option,
            value: value.to_owned(),
            expected: "true or false",
        }),
    }
}

pub(super) fn parse_selection(value: &str) -> Result<DateSelection, UsageError> {
    match value {
        "any" => Ok(DateSelection::Any),
        "earliest" => Ok(DateSelection::Earliest),
        "latest" => Ok(DateSelection::Latest),
        _ => Err(UsageError::InvalidValue {
            option: "--date-selection",
            value: value.to_owned(),
            expected: "any, earliest, or latest",
        }),
    }
}

pub(super) fn build(
    arguments: &[String],
    limit: Option<u32>,
    date: bool,
    today: Option<JournalDate>,
    flags: PageFilterFlags,
) -> Result<Command, UsageError> {
    expect_no_arguments("filter-pages", arguments)?;

    let mut filter = PageFilter::new(limit.unwrap_or(DEFAULT_PAGE_FILTER_LIMIT));
    if let Some(kind) = flags.kind {
        filter = filter.with_kind(kind);
    }
    if let Some(has_file) = flags.has_file {
        filter = filter.with_has_file(has_file);
    }
    for key in flags.with_properties {
        filter = filter.with_property(key);
    }
    for key in flags.without_properties {
        filter = filter.without_property(key);
    }
    for (key, value) in flags.property_values {
        filter = filter.with_property_value(key, value);
    }
    for (key, value) in flags.without_property_values {
        filter = filter.without_property_value(key, value);
    }

    let has_date_flags = flags.date_selection.is_some()
        || flags.date_min.is_some()
        || flags.date_max.is_some()
        || flags.date_after.is_some()
        || flags.date_before.is_some();

    if let Some(property) = flags.date_property {
        if flags.date_min.is_some() && flags.date_after.is_some() {
            return Err(UsageError::InvalidValue {
                option: "--date-after",
                value: flags.date_after.unwrap_or_default(),
                expected: "either --date-min or --date-after, not both",
            });
        }
        if flags.date_max.is_some() && flags.date_before.is_some() {
            return Err(UsageError::InvalidValue {
                option: "--date-before",
                value: flags.date_before.unwrap_or_default(),
                expected: "either --date-max or --date-before, not both",
            });
        }

        let min = if let Some(raw) = flags.date_min {
            Some(DateBound::inclusive(resolve_bound(
                "--date-min",
                &raw,
                today,
            )?))
        } else if let Some(raw) = flags.date_after {
            Some(DateBound::exclusive(resolve_bound(
                "--date-after",
                &raw,
                today,
            )?))
        } else {
            None
        };

        let max = if let Some(raw) = flags.date_max {
            Some(DateBound::inclusive(resolve_bound(
                "--date-max",
                &raw,
                today,
            )?))
        } else if let Some(raw) = flags.date_before {
            Some(DateBound::exclusive(resolve_bound(
                "--date-before",
                &raw,
                today,
            )?))
        } else {
            None
        };

        let selection = flags.date_selection.unwrap_or(DateSelection::Latest);
        filter =
            filter.with_date_filter(PagePropertyDateFilter::new(property, selection, min, max));
    } else if has_date_flags {
        return Err(UsageError::InvalidValue {
            option: "--date-property",
            value: String::new(),
            expected: "a property name whenever --date-selection or date bounds are given",
        });
    }

    filter
        .validate()
        .map_err(|error| UsageError::InvalidValue {
            option: "filter-pages",
            value: error.to_string(),
            expected: "a valid page filter",
        })?;

    Ok(Command::FilterPages { filter, date })
}

fn resolve_bound(
    option: &'static str,
    raw: &str,
    today: Option<JournalDate>,
) -> Result<JournalDate, UsageError> {
    let operand = DateOperand::parse_date_or_offset(raw).map_err(|_| UsageError::InvalidValue {
        option,
        value: raw.to_owned(),
        expected: "YYYY-MM-DD or a relative date offset (today, yesterday, tomorrow, ±Nd/w/m/y)",
    })?;
    match operand {
        DateOperand::Day(day) => Ok(day),
        other if other.is_relative() => {
            let today = today.ok_or_else(|| UsageError::InvalidValue {
                option,
                value: raw.to_owned(),
                expected: "an explicit --today YYYY-MM-DD when using a relative date offset",
            })?;
            other
                .resolve_with_today(today)
                .map_err(|_| UsageError::InvalidValue {
                    option,
                    value: raw.to_owned(),
                    expected: "a calendar day within supported range",
                })?
                .ok_or_else(|| UsageError::InvalidValue {
                    option,
                    value: raw.to_owned(),
                    expected: "YYYY-MM-DD or a relative date offset",
                })
        }
        _ => Err(UsageError::InvalidValue {
            option,
            value: raw.to_owned(),
            expected: "YYYY-MM-DD or a relative date offset",
        }),
    }
}

#[cfg(test)]
mod tests {
    use logseq_graph::domain::{
        DateBound, DateSelection, JournalDate, PageFilter, PageKind, PagePropertyDateFilter,
    };

    use super::super::super::test_support::{invocation, parse_words};
    use super::super::super::{Command, UsageError};

    #[test]
    fn parses_filter_pages_with_relative_dates_and_explicit_today() {
        let parsed = invocation(&[
            "filter-pages",
            "--kind",
            "page",
            "--has-file",
            "true",
            "--without-property",
            "archived",
            "--property-value",
            "type=[[AV]]",
            "--without-property-value",
            "status=archived",
            "--date-property",
            "verified",
            "--date-selection",
            "latest",
            "--date-before",
            "-30d",
            "--today",
            "2026-04-01",
            "--limit",
            "25",
            "--date",
        ]);
        let expected_day = JournalDate::new(2026, 3, 2).expect("valid day");
        assert_eq!(
            parsed.command,
            Command::FilterPages {
                filter: PageFilter::new(25)
                    .with_kind(PageKind::Page)
                    .with_has_file(true)
                    .without_property("archived")
                    .with_property_value("type", "[[AV]]")
                    .without_property_value("status", "archived")
                    .with_date_filter(PagePropertyDateFilter::new(
                        "verified",
                        DateSelection::Latest,
                        None,
                        Some(DateBound::exclusive(expected_day)),
                    )),
                date: true,
            }
        );
    }

    #[test]
    fn rejects_relative_date_without_today_and_filter_flags_on_other_commands() {
        let missing_today = parse_words(&[
            "filter-pages",
            "--date-property",
            "verified",
            "--date-max",
            "-60d",
        ]);
        assert!(matches!(
            missing_today,
            Err(UsageError::InvalidValue { .. })
        ));

        let wrong_cmd = parse_words(&["pages", "--kind", "page"]);
        assert!(matches!(
            wrong_cmd,
            Err(UsageError::CommandNotForOption {
                option: "--kind",
                ..
            })
        ));

        let missing_equals = parse_words(&["filter-pages", "--property-value", "type"]);
        assert!(matches!(
            missing_equals,
            Err(UsageError::InvalidValue {
                option: "--property-value",
                ..
            })
        ));
    }
}
