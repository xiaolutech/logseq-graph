//! Typed page-filter request and result values (ADR-0020, ADR-0021).
//!
//! A page filter is an extension read over projected page facts: page kind, file presence,
//! preamble property presence or absence, and journal-date property references. It is separate
//! from the Logseq simple-query DSL and never reads the system clock.

use std::fmt;

use super::{JournalDate, PageKind, PageSummary};

/// Which resolved journal date of a page property is tested against the filter bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateSelection {
    /// At least one resolved journal-date reference satisfies the bounds.
    Any,
    /// The minimum calendar date among resolved references satisfies the bounds.
    Earliest,
    /// The maximum calendar date among resolved references satisfies the bounds.
    Latest,
}

impl DateSelection {
    /// Stable wire spelling of this selection mode.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Earliest => "earliest",
            Self::Latest => "latest",
        }
    }
}

/// One explicit calendar-day bound with its inclusivity stated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateBound {
    date: JournalDate,
    inclusive: bool,
}

impl DateBound {
    /// Build a bound at `date` with explicit inclusivity.
    pub const fn new(date: JournalDate, inclusive: bool) -> Self {
        Self { date, inclusive }
    }

    /// Inclusive bound (`>= date` as a lower bound, `<= date` as an upper bound).
    pub const fn inclusive(date: JournalDate) -> Self {
        Self::new(date, true)
    }

    /// Exclusive bound (`> date` as a lower bound, `< date` as an upper bound).
    pub const fn exclusive(date: JournalDate) -> Self {
        Self::new(date, false)
    }

    /// The bound's calendar date.
    pub const fn date(self) -> JournalDate {
        self.date
    }

    /// Whether `self.date()` itself satisfies the bound.
    pub const fn is_inclusive(self) -> bool {
        self.inclusive
    }
}

/// Typed journal-date predicate over one page-preamble property key (ADR-0021).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagePropertyDateFilter {
    key: String,
    selection: DateSelection,
    min: Option<DateBound>,
    max: Option<DateBound>,
}

impl PagePropertyDateFilter {
    /// Build a date filter for `key` with a selection mode and one or two explicit bounds.
    pub fn new(
        key: impl Into<String>,
        selection: DateSelection,
        min: Option<DateBound>,
        max: Option<DateBound>,
    ) -> Self {
        Self {
            key: key.into(),
            selection,
            min,
            max,
        }
    }

    /// Property key as written by the caller (normalized at execution time via the shared rule).
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Which resolved date (`any`, `earliest`, or `latest`) is tested against the bounds.
    pub const fn selection(&self) -> DateSelection {
        self.selection
    }

    /// Optional lower bound.
    pub const fn min(&self) -> Option<DateBound> {
        self.min
    }

    /// Optional upper bound.
    pub const fn max(&self) -> Option<DateBound> {
        self.max
    }

    /// Validate that the property key and date bounds are well-formed.
    pub fn validate(&self) -> Result<(), PageFilterError> {
        validate_property_key(&self.key)?;
        if self.min.is_none() && self.max.is_none() {
            return Err(PageFilterError::MissingDateBounds {
                key: self.key.clone(),
            });
        }
        if let (Some(min), Some(max)) = (self.min, self.max) {
            if min.date > max.date || (min.date == max.date && !(min.inclusive && max.inclusive)) {
                return Err(PageFilterError::InvalidDateBounds {
                    key: self.key.clone(),
                    min,
                    max,
                });
            }
        }
        Ok(())
    }
}

/// Equality predicate over the latest value of one page-preamble property line.
///
/// Value comparison follows the same rule as the simple query `(page-property key value)`.
/// A negated predicate also matches pages that do not state the property at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagePropertyValueFilter {
    key: String,
    value: String,
    negated: bool,
}

impl PagePropertyValueFilter {
    /// Require the latest value of `key` to match `value`.
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            negated: false,
        }
    }

    /// Match pages whose latest value does not match, including pages without the property.
    pub fn negated(mut self) -> Self {
        self.negated = true;
        self
    }

    /// Property key as written by the caller (normalized at execution time via the shared rule).
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Value to compare with the latest line of the property, using simple-query semantics.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Whether the equality result is inverted.
    pub const fn is_negated(&self) -> bool {
        self.negated
    }

    /// Validate that the property key is well-formed.
    pub fn validate(&self) -> Result<(), PageFilterError> {
        validate_property_key(&self.key)
    }
}

/// Typed filter criteria for [`Reads::filter_pages`](crate::engine::Reads::filter_pages).
///
/// Every stated criterion combines by conjunction. `limit` is always explicit and caps the number
/// of returned summaries; [`PageFilterResult::truncated`] reports when more pages matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageFilter {
    kind: Option<PageKind>,
    has_file: Option<bool>,
    with_properties: Vec<String>,
    without_properties: Vec<String>,
    date_filters: Vec<PagePropertyDateFilter>,
    property_value_filters: Vec<PagePropertyValueFilter>,
    limit: u32,
}

impl PageFilter {
    /// Build a filter matching any page up to `limit` results.
    pub const fn new(limit: u32) -> Self {
        Self {
            kind: None,
            has_file: None,
            with_properties: Vec::new(),
            without_properties: Vec::new(),
            date_filters: Vec::new(),
            property_value_filters: Vec::new(),
            limit,
        }
    }

    /// Restrict results to regular pages or journals.
    pub const fn with_kind(mut self, kind: PageKind) -> Self {
        self.kind = Some(kind);
        self
    }

    /// Restrict results to file-backed pages (`true`) or derived no-file pages (`false`).
    pub const fn with_has_file(mut self, has_file: bool) -> Self {
        self.has_file = Some(has_file);
        self
    }

    /// Require a named property to be present in the page preamble.
    pub fn with_property(mut self, key: impl Into<String>) -> Self {
        self.with_properties.push(key.into());
        self
    }

    /// Require a named property to be absent from the page preamble.
    pub fn without_property(mut self, key: impl Into<String>) -> Self {
        self.without_properties.push(key.into());
        self
    }

    /// Require a page-preamble property's resolved journal dates to satisfy `filter`.
    pub fn with_date_filter(mut self, filter: PagePropertyDateFilter) -> Self {
        self.date_filters.push(filter);
        self
    }

    /// Require the latest value of a page-preamble property to match a value.
    pub fn with_property_value(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.property_value_filters
            .push(PagePropertyValueFilter::new(key, value));
        self
    }

    /// Require the latest value not to match, including pages without the property.
    pub fn without_property_value(
        mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.property_value_filters
            .push(PagePropertyValueFilter::new(key, value).negated());
        self
    }

    /// Requested page kind, if restricted.
    pub const fn kind(&self) -> Option<PageKind> {
        self.kind
    }

    /// Requested file presence, if restricted.
    pub const fn has_file(&self) -> Option<bool> {
        self.has_file
    }

    /// Property keys required to be present in the page preamble.
    pub fn with_properties(&self) -> &[String] {
        &self.with_properties
    }

    /// Property keys required to be absent from the page preamble.
    pub fn without_properties(&self) -> &[String] {
        &self.without_properties
    }

    /// Typed journal-date predicates over page-preamble properties.
    pub fn date_filters(&self) -> &[PagePropertyDateFilter] {
        &self.date_filters
    }

    /// Typed equality predicates over page-preamble property values.
    pub fn property_value_filters(&self) -> &[PagePropertyValueFilter] {
        &self.property_value_filters
    }

    /// Maximum number of page summaries to return.
    pub const fn limit(&self) -> u32 {
        self.limit
    }

    /// Validate all keys and bounds before running any freshness scan or SQL query.
    pub fn validate(&self) -> Result<(), PageFilterError> {
        for key in &self.with_properties {
            validate_property_key(key)?;
        }
        for key in &self.without_properties {
            validate_property_key(key)?;
        }
        for filter in &self.date_filters {
            filter.validate()?;
        }
        for filter in &self.property_value_filters {
            filter.validate()?;
        }
        Ok(())
    }
}

/// Bounded page-filter answer in deterministic folded page-name order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageFilterResult {
    pages: Vec<PageSummary>,
    truncated: bool,
}

impl PageFilterResult {
    pub(crate) fn new(pages: Vec<PageSummary>, truncated: bool) -> Self {
        Self { pages, truncated }
    }

    /// Matching page summaries up to the requested limit, ordered by folded page name.
    pub fn pages(&self) -> &[PageSummary] {
        &self.pages
    }

    /// Consume the result and return its page summaries.
    pub fn into_pages(self) -> Vec<PageSummary> {
        self.pages
    }

    /// Whether more pages matched than the requested limit allowed.
    pub const fn truncated(&self) -> bool {
        self.truncated
    }
}

/// Why a [`PageFilter`] was rejected before executing against the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageFilterError {
    /// A property key was empty or whitespace-only.
    EmptyPropertyKey,
    /// A property key contained whitespace and cannot name a Logseq property.
    InvalidPropertyKey {
        /// The rejected key as supplied.
        key: String,
    },
    /// A journal-date filter stated neither a lower nor an upper bound.
    MissingDateBounds {
        /// The property key whose date filter had no bounds.
        key: String,
    },
    /// A journal-date filter's lower and upper bounds admit no calendar day.
    InvalidDateBounds {
        /// The property key whose bounds conflicted.
        key: String,
        /// The lower bound.
        min: DateBound,
        /// The upper bound.
        max: DateBound,
    },
}

impl fmt::Display for PageFilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPropertyKey => write!(f, "property key must not be empty"),
            Self::InvalidPropertyKey { key } => {
                write!(f, "property key {key:?} must not contain whitespace")
            }
            Self::MissingDateBounds { key } => {
                write!(
                    f,
                    "date filter for property {key:?} needs at least one bound"
                )
            }
            Self::InvalidDateBounds { key, min, max } => {
                let low = if min.inclusive { ">=" } else { ">" };
                let high = if max.inclusive { "<=" } else { "<" };
                write!(
                    f,
                    "date filter for property {key:?} has empty range ({low} {} and {high} {})",
                    min.date, max.date
                )
            }
        }
    }
}

impl std::error::Error for PageFilterError {}

fn validate_property_key(key: &str) -> Result<(), PageFilterError> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err(PageFilterError::EmptyPropertyKey);
    }
    if trimmed.contains(char::is_whitespace) {
        return Err(PageFilterError::InvalidPropertyKey {
            key: key.to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i64, m: u32, d: u32) -> JournalDate {
        JournalDate::new(y, m, d).expect("valid date")
    }

    #[test]
    fn validates_keys_and_date_bounds() {
        let ok = PageFilter::new(50)
            .with_kind(PageKind::Page)
            .with_has_file(true)
            .with_property("verified")
            .without_property("archived")
            .with_date_filter(PagePropertyDateFilter::new(
                "verified",
                DateSelection::Latest,
                Some(DateBound::inclusive(day(2026, 1, 1))),
                Some(DateBound::inclusive(day(2026, 1, 1))),
            ));
        assert_eq!(ok.validate(), Ok(()));

        assert_eq!(
            PageFilter::new(10).with_property("  ").validate(),
            Err(PageFilterError::EmptyPropertyKey)
        );
        assert_eq!(
            PageFilter::new(10).without_property("a b").validate(),
            Err(PageFilterError::InvalidPropertyKey {
                key: "a b".to_owned()
            })
        );
        assert_eq!(
            PageFilter::new(10)
                .with_property_value("a b", "value")
                .validate(),
            Err(PageFilterError::InvalidPropertyKey {
                key: "a b".to_owned()
            })
        );
        assert_eq!(
            PagePropertyDateFilter::new("verified", DateSelection::Any, None, None).validate(),
            Err(PageFilterError::MissingDateBounds {
                key: "verified".to_owned()
            })
        );
        let min = DateBound::exclusive(day(2026, 1, 1));
        let max = DateBound::inclusive(day(2026, 1, 1));
        assert_eq!(
            PagePropertyDateFilter::new("verified", DateSelection::Latest, Some(min), Some(max))
                .validate(),
            Err(PageFilterError::InvalidDateBounds {
                key: "verified".to_owned(),
                min,
                max,
            })
        );
        let later = DateBound::inclusive(day(2026, 2, 1));
        let earlier = DateBound::inclusive(day(2026, 1, 1));
        assert_eq!(
            PagePropertyDateFilter::new(
                "verified",
                DateSelection::Earliest,
                Some(later),
                Some(earlier)
            )
            .validate(),
            Err(PageFilterError::InvalidDateBounds {
                key: "verified".to_owned(),
                min: later,
                max: earlier,
            })
        );
    }

    #[test]
    fn shared_date_operand_parses_iso_and_relative_dates() {
        use crate::domain::DateOperand;

        let today = day(2026, 12, 16);
        let iso = DateOperand::parse_date_or_offset("2026-10-17").expect("iso");
        assert!(!iso.is_relative());
        assert_eq!(iso.resolve_with_today(today), Ok(Some(day(2026, 10, 17))));

        let rel = DateOperand::parse_date_or_offset("-60d").expect("relative");
        assert!(rel.is_relative());
        assert_eq!(rel.resolve_with_today(today), Ok(Some(day(2026, 10, 17))));

        let months = DateOperand::parse_date_or_offset("-2m").expect("months");
        assert!(months.is_relative());
        assert_eq!(
            months.resolve_with_today(today),
            Ok(Some(day(2026, 10, 16)))
        );
    }
}
