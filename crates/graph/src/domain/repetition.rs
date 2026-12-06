//! The repetition a planning stamp can carry, as a value a caller can read and compare.
//!
//! Logseq writes a repeater inside a planning stamp: `<2026-12-01 Tue .+1w>`. The spelling has two
//! parts — a cadence prefix (`+`, `++`, `.+`) and an interval such as `1w` — and org's grammar
//! also allows a warning suffix after a slash (`+1m/3d`, whose unit is independent of the
//! repeater's). This module is the cadence and the interval as public values, so a caller that
//! must show or set one never re-implements the grammar.
//!
//! The `/…` warning suffix is deliberately outside this value: it carries its own unit, so a
//! caller that read it as a bare number would write back a spelling that means something else.
//! [`Repetition::parse`] refuses a spelling that carries one, and the repeater edit refuses to
//! rewrite such a stamp.
//!
//! The types are plain values, like the rest of the domain: no IO, no SQL.

use std::fmt;

/// What a completion does to a repeating task's date.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cadence {
    /// `+`: advance by one step from the written date, whatever day it is completed.
    Once,
    /// `++`: advance only when the task is due; completing early leaves the date alone.
    IfDue,
    /// `.+`: advance until the result is in the future, skipping every missed occurrence.
    UntilFuture,
}

impl Cadence {
    /// Every cadence, in the order a picker offers them.
    pub const ALL: [Self; 3] = [Self::Once, Self::IfDue, Self::UntilFuture];

    /// The prefix the spelling starts with.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Once => "+",
            Self::IfDue => "++",
            Self::UntilFuture => ".+",
        }
    }
}

impl fmt::Display for Cadence {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The unit a repetition counts in. Logseq has no working-day unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RepeatUnit {
    /// `h`.
    Hour,
    /// `d`.
    Day,
    /// `w`.
    Week,
    /// `m`.
    Month,
    /// `y`.
    Year,
}

impl RepeatUnit {
    /// Every unit, in the order a picker offers them (finest first).
    pub const ALL: [Self; 5] = [Self::Hour, Self::Day, Self::Week, Self::Month, Self::Year];

    /// The single letter the spelling uses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hour => "h",
            Self::Day => "d",
            Self::Week => "w",
            Self::Month => "m",
            Self::Year => "y",
        }
    }

    /// The unit a letter stands for, if it is one of Logseq's five.
    pub fn parse(unit: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|candidate| candidate.as_str() == unit)
    }
}

impl fmt::Display for RepeatUnit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A parsed repeater: how often a task comes back, and what a completion does to its date.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Repetition {
    cadence: Cadence,
    count: u32,
    unit: RepeatUnit,
}

impl Repetition {
    /// Build one from its parts. A zero count is not a rhythm, so it is refused rather than
    /// written back as a spelling the parser would reject.
    pub fn new(cadence: Cadence, count: u32, unit: RepeatUnit) -> Option<Self> {
        (count > 0).then_some(Self {
            cadence,
            count,
            unit,
        })
    }

    /// Parse a repeater exactly as it is written inside a planning stamp, e.g. `.+1w`.
    ///
    /// The spelling must be the whole token: surrounding whitespace and any trailing text are
    /// refused, so a caller that read the token from a stamp cannot silently accept a prefix of
    /// it. A spelling that carries a `/…` warning suffix is refused (see the module docs).
    pub fn parse(spelling: &str) -> Option<Self> {
        if spelling.contains('/') {
            return None;
        }
        // Longest prefix first, so `++1d` is not read as `+` followed by `+1d`.
        let (cadence, rest) = Cadence::ALL
            .into_iter()
            .filter_map(|cadence| Some((cadence, spelling.strip_prefix(cadence.as_str())?)))
            .max_by_key(|(cadence, _)| cadence.as_str().len())?;
        let (count, unit) = rest.split_at_checked(rest.len().checked_sub(1)?)?;
        let count = decimal(count)?;
        let unit = RepeatUnit::parse(unit)?;
        Self::new(cadence, count, unit)
    }

    /// The rhythm a written repeater states, ignoring any `/…` warning suffix.
    ///
    /// A stamp's token can carry a warning the rhythm does not own (`+1m/3d` repeats monthly and
    /// warns three days ahead), and [`Self::parse`] refuses such a token on purpose. A reader that
    /// only wants to say *how often* the task comes back asks here, so it never has to read an
    /// unparsable token as "no repeater at all" — the distinction a caller picking which planning
    /// field to write back depends on.
    pub fn parse_rhythm(spelling: &str) -> Option<Self> {
        let rhythm = spelling
            .split_once('/')
            .map_or(spelling, |(rhythm, _)| rhythm);
        Self::parse(rhythm)
    }

    /// What a completion does to the date.
    pub const fn cadence(self) -> Cadence {
        self.cadence
    }

    /// How many units each step spans.
    pub const fn count(self) -> u32 {
        self.count
    }

    /// The unit the count is in.
    pub const fn unit(self) -> RepeatUnit {
        self.unit
    }

    /// The canonical spelling: the cadence prefix, the count and the unit. Logseq accepts leading
    /// zeros in the count; this always writes it unpadded.
    pub fn spelling(self) -> String {
        let Self {
            cadence,
            count,
            unit,
        } = self;
        format!("{cadence}{count}{unit}")
    }
}

impl fmt::Display for Repetition {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.spelling())
    }
}

/// A positive decimal number with no sign and no more than the grammar's ten digits.
fn decimal(digits: &str) -> Option<u32> {
    (!digits.is_empty() && digits.len() <= 10 && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
        .filter(|value| *value > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cadence_and_unit_round_trips_through_its_spelling() {
        for cadence in Cadence::ALL {
            for unit in RepeatUnit::ALL {
                for count in [1, 3, 12] {
                    let repetition =
                        Repetition::new(cadence, count, unit).expect("valid repetition");
                    let spelling = repetition.spelling();
                    assert_eq!(
                        Repetition::parse(&spelling),
                        Some(repetition),
                        "{spelling} did not round-trip"
                    );
                }
            }
        }
    }

    #[test]
    fn a_leading_zero_is_accepted_and_written_canonically() {
        assert_eq!(
            Repetition::parse("+01d"),
            Repetition::new(Cadence::Once, 1, RepeatUnit::Day)
        );
        assert_eq!(
            Repetition::new(Cadence::Once, 1, RepeatUnit::Day).map(Repetition::spelling),
            Some("+1d".to_owned())
        );
    }

    #[test]
    fn the_longest_cadence_prefix_wins() {
        for (spelling, cadence) in [
            ("+1d", Cadence::Once),
            ("++1d", Cadence::IfDue),
            (".+1d", Cadence::UntilFuture),
        ] {
            assert_eq!(
                Repetition::parse(spelling).map(Repetition::cadence),
                Some(cadence),
                "{spelling}"
            );
        }
    }

    #[test]
    fn a_warning_suffix_is_refused_rather_than_read_as_a_bare_number() {
        // `+1m/3d` warns three days ahead; its `d` is not the repeater's unit, so reading the
        // suffix as digits alone would write back a spelling that means something else.
        for spelling in ["+1m/3d", "++2d/3d", "+1d/2"] {
            assert_eq!(Repetition::parse(spelling), None, "{spelling:?} parsed");
        }
    }

    #[test]
    fn malformed_spellings_are_refused() {
        for spelling in [
            "",
            "1d",
            "1",
            "+",
            "+d",
            "+0d",
            "++0d",
            "+1x",
            "+1",
            "+1dd",
            "+ 1d",
            " +1d",
            "+1d ",
            "+12345678901d",
            "-1d",
        ] {
            assert_eq!(Repetition::parse(spelling), None, "{spelling:?} parsed");
        }
    }

    #[test]
    fn a_zero_count_is_not_a_repetition() {
        assert_eq!(Repetition::new(Cadence::Once, 0, RepeatUnit::Day), None);
    }
}
