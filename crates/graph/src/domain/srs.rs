//! Logseq 0.10.9's SM-5 flashcard scheduling as pure domain values.
//!
//! No clock, configuration store, filesystem, or global matrix is read here. A caller supplies the
//! review time, validated configuration, and OF matrix, then receives the six property values to
//! write and the updated matrix to persist wherever it owns that state.

use std::fmt;

use jiff::{tz::TimeZone, SignedDuration, Timestamp};

/// The SM-5 tuning values Logseq exposes as `:srs/initial-interval` and
/// `:srs/learning-fraction`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SrsConfig {
    initial_interval: f64,
    learning_fraction: f64,
}

impl SrsConfig {
    /// Validate explicit SM-5 configuration.
    ///
    /// The initial interval is a positive finite number of days. The learning fraction is finite
    /// and strictly between zero and one. Defaults are 4 and 0.5, as in Logseq 0.10.9.
    pub fn new(initial_interval: f64, learning_fraction: f64) -> Result<Self, ReviewError> {
        if !initial_interval.is_finite() || initial_interval <= 0.0 {
            return Err(ReviewError::InvalidInitialInterval(initial_interval));
        }
        if !learning_fraction.is_finite() || learning_fraction <= 0.0 || learning_fraction >= 1.0 {
            return Err(ReviewError::InvalidLearningFraction(learning_fraction));
        }
        Ok(Self {
            initial_interval,
            learning_fraction,
        })
    }

    /// Initial interval in days used when the OF matrix has no value at repetition zero or one.
    pub fn initial_interval(self) -> f64 {
        self.initial_interval
    }

    /// How quickly one review moves an OF value toward its score-adjusted value.
    pub fn learning_fraction(self) -> f64 {
        self.learning_fraction
    }
}

impl Default for SrsConfig {
    fn default() -> Self {
        Self {
            initial_interval: 4.0,
            learning_fraction: 0.5,
        }
    }
}

/// Logseq's repetition/ease-factor indexed optimal-factor matrix.
///
/// Entries are kept in insertion order. Setting the same numeric `(repeats, ease_factor)` key
/// replaces its value without changing that order; persistence is deliberately the caller's job.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OfMatrix {
    entries: Vec<OfMatrixEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct OfMatrixEntry {
    repeats: u64,
    ease_factor: f64,
    factor: f64,
}

impl OfMatrix {
    /// Insert or replace one finite optimal factor under a finite ease-factor key.
    pub fn set(&mut self, repeats: u64, ease_factor: f64, factor: f64) -> Result<(), ReviewError> {
        finite(ease_factor, "ease_factor")?;
        finite(factor, "factor")?;
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.repeats == repeats && entry.ease_factor == ease_factor)
        {
            entry.factor = factor;
        } else {
            self.entries.push(OfMatrixEntry {
                repeats,
                ease_factor,
                factor,
            });
        }
        Ok(())
    }

    /// The stated factor, without applying Logseq's initial-interval or ease-factor fallback.
    pub fn factor(&self, repeats: u64, ease_factor: f64) -> Option<f64> {
        self.entries
            .iter()
            .find(|entry| entry.repeats == repeats && entry.ease_factor == ease_factor)
            .map(|entry| entry.factor)
    }

    /// Every `(repeats, ease_factor, optimal_factor)` entry in insertion order.
    pub fn entries(&self) -> impl Iterator<Item = (u64, f64, f64)> + '_ {
        self.entries
            .iter()
            .map(|entry| (entry.repeats, entry.ease_factor, entry.factor))
    }

    /// Number of distinct matrix keys.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no factors have been learned or supplied.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn get_or_default(&self, repeats: u64, ease_factor: f64, config: SrsConfig) -> f64 {
        self.factor(repeats, ease_factor)
            .unwrap_or(if repeats <= 1 {
                config.initial_interval
            } else {
                ease_factor
            })
    }
}

/// The review facts that participate in due checks and SM-5 scheduling.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewState {
    last_interval: f64,
    repeats: u64,
    ease_factor: f64,
    next_schedule: Option<Timestamp>,
}

impl ReviewState {
    /// Construct state from explicit values, rejecting non-finite numeric properties.
    ///
    /// `last_interval` is retained for fidelity with the card properties; Logseq's SM-5 function
    /// accepts it but does not use it in the next-interval formula.
    pub fn new(
        last_interval: f64,
        repeats: u64,
        ease_factor: f64,
        next_schedule: Option<Timestamp>,
    ) -> Result<Self, ReviewError> {
        finite(last_interval, "last_interval")?;
        finite(ease_factor, "ease_factor")?;
        Ok(Self {
            last_interval,
            repeats,
            ease_factor,
            next_schedule,
        })
    }

    /// Apply Logseq's defaults to missing or invalid property values.
    ///
    /// Defaults are last interval -1, zero repeats, and ease factor 2.5. An absent or unparseable
    /// next schedule is `None`, which makes a repeated card due just as Logseq's query does.
    pub fn from_optional(
        last_interval: Option<f64>,
        repeats: Option<u64>,
        ease_factor: Option<f64>,
        next_schedule: Option<Timestamp>,
    ) -> Self {
        Self {
            last_interval: last_interval
                .filter(|value| value.is_finite())
                .unwrap_or(-1.0),
            repeats: repeats.unwrap_or(0),
            ease_factor: ease_factor.filter(|value| value.is_finite()).unwrap_or(2.5),
            next_schedule,
        }
    }

    /// Last written interval in days after defaults.
    pub fn last_interval(&self) -> f64 {
        self.last_interval
    }

    /// Number of repetitions after defaults.
    pub fn repeats(&self) -> u64 {
        self.repeats
    }

    /// Current ease factor after defaults.
    pub fn ease_factor(&self) -> f64 {
        self.ease_factor
    }

    /// Next scheduled instant, when the card stated a valid one.
    pub fn next_schedule(&self) -> Option<Timestamp> {
        self.next_schedule
    }

    /// Logseq's due rule at an explicit instant.
    ///
    /// A new card, a missing schedule, or a schedule strictly before `now` is due. A schedule equal
    /// to `now` is not due yet.
    pub fn is_due_at(&self, now: Timestamp) -> bool {
        self.repeats < 1 || self.next_schedule.is_none_or(|schedule| schedule < now)
    }

    /// Score this card from 0 through 5 and calculate its next properties and OF matrix.
    ///
    /// Uses UTC for the review day. Use [`Self::review_in_zone`] for a local review day.
    pub fn review(
        &self,
        score: u8,
        matrix: &OfMatrix,
        config: SrsConfig,
        now: Timestamp,
    ) -> Result<ReviewOutcome, ReviewError> {
        self.review_in_zone(score, matrix, config, now, &TimeZone::UTC)
    }

    /// Review using the given time zone to determine tomorrow for a failed score.
    ///
    /// Scores below 3 return last interval -1 and one repetition while preserving the old ease
    /// factor, but still update the OF matrix and schedule the next review for the start of
    /// tomorrow. Other scores increment repetitions and round the interval and ease factor to
    /// two decimals.
    pub fn review_in_zone(
        &self,
        score: u8,
        matrix: &OfMatrix,
        config: SrsConfig,
        now: Timestamp,
        zone: &TimeZone,
    ) -> Result<ReviewOutcome, ReviewError> {
        if score > 5 {
            return Err(ReviewError::InvalidScore(score));
        }
        let next_repeats = if score < 3 {
            1
        } else {
            self.repeats
                .checked_add(1)
                .ok_or(ReviewError::RepeatsOverflow)?
        };
        let quality = f64::from(score);
        let delta = 5.0 - quality;
        // Keep Clojure's grouping: ef + (0.1 - product), not (ef + 0.1) - product. Besides being
        // the stated formula, the unrounded value is the exact key used for interval OF lookups.
        let next_ease = (self.ease_factor + (0.1 - delta * (0.08 + 0.02 * delta))).max(1.3);

        let mut next_matrix = matrix.clone();
        let old_of = matrix.get_or_default(self.repeats, self.ease_factor, config);
        let adjusted_of = old_of * (0.72 + quality * 0.07);
        let learned_of =
            (1.0 - config.learning_fraction) * old_of + config.learning_fraction * adjusted_of;
        next_matrix.set(self.repeats, self.ease_factor, round2(learned_of))?;

        let calculated_interval = interval(self.repeats, next_ease, &next_matrix, config)?;
        let (last_interval, ease_factor) = if score < 3 {
            (-1.0, self.ease_factor)
        } else {
            (round2(calculated_interval), round2(next_ease))
        };
        if !last_interval.is_finite() || !ease_factor.is_finite() {
            return Err(ReviewError::NonFiniteResult);
        }
        // Logseq adds `24 * interval` hours through JavaScript's setUTCHours, which truncates the
        // fractional hour; the stored interval keeps its two decimals.
        let next_schedule = if score < 3 {
            let tomorrow = now
                .to_zoned_datetime(zone.clone())
                .date()
                .tomorrow()
                .map_err(|_| ReviewError::ScheduleOverflow)?;
            zone.to_timestamp(tomorrow.at(0, 0, 0, 0))
                .map_err(|_| ReviewError::ScheduleOverflow)?
        } else {
            let hours = (24.0 * last_interval.max(0.0)).trunc();
            let duration = SignedDuration::try_from_secs_f64(hours * 3_600.0)
                .map_err(|_| ReviewError::ScheduleOverflow)?;
            now.checked_add(duration)
                .map_err(|_| ReviewError::ScheduleOverflow)?
        };
        Ok(ReviewOutcome {
            last_interval,
            repeats: next_repeats,
            ease_factor,
            next_schedule,
            last_reviewed: now,
            last_score: score,
            of_matrix: next_matrix,
        })
    }
}

impl Default for ReviewState {
    fn default() -> Self {
        Self {
            last_interval: -1.0,
            repeats: 0,
            ease_factor: 2.5,
            next_schedule: None,
        }
    }
}

/// The six card property values and new OF matrix produced by one score.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewOutcome {
    last_interval: f64,
    repeats: u64,
    ease_factor: f64,
    next_schedule: Timestamp,
    last_reviewed: Timestamp,
    last_score: u8,
    of_matrix: OfMatrix,
}

impl ReviewOutcome {
    /// New `card-last-interval`, in days, including -1 after a failed review.
    pub fn last_interval(&self) -> f64 {
        self.last_interval
    }

    /// New `card-repeats`.
    pub fn repeats(&self) -> u64 {
        self.repeats
    }

    /// New `card-ease-factor`.
    pub fn ease_factor(&self) -> f64 {
        self.ease_factor
    }

    /// New `card-next-schedule`: the start of tomorrow for failures, or review time plus
    /// `24 * interval` truncated to whole hours for successes.
    pub fn next_schedule(&self) -> Timestamp {
        self.next_schedule
    }

    /// New `card-last-reviewed`, exactly the explicit review time.
    pub fn last_reviewed(&self) -> Timestamp {
        self.last_reviewed
    }

    /// New `card-last-score`.
    pub fn last_score(&self) -> u8 {
        self.last_score
    }

    /// Updated OF matrix, returned separately because it is not one of the block's properties.
    pub fn of_matrix(&self) -> &OfMatrix {
        &self.of_matrix
    }

    /// Consume the outcome to take ownership of its updated matrix.
    pub fn into_of_matrix(self) -> OfMatrix {
        self.of_matrix
    }
}

/// Why explicit review state, configuration, or scheduling could not be used.
#[derive(Debug, Clone, PartialEq)]
pub enum ReviewError {
    /// A score outside Logseq's inclusive 0–5 range.
    InvalidScore(u8),
    /// A numeric input was NaN or infinite.
    NonFiniteValue {
        /// Input name.
        field: &'static str,
        /// Rejected value.
        value: f64,
    },
    /// Initial interval was not positive and finite.
    InvalidInitialInterval(f64),
    /// Learning fraction was not strictly between zero and one.
    InvalidLearningFraction(f64),
    /// The repetition counter cannot be incremented.
    RepeatsOverflow,
    /// The formula produced a non-finite property.
    NonFiniteResult,
    /// The interval cannot be represented or added to the supplied timestamp.
    ScheduleOverflow,
}

fn finite(value: f64, field: &'static str) -> Result<(), ReviewError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(ReviewError::NonFiniteValue { field, value })
    }
}

fn interval(
    repeats: u64,
    ease_factor: f64,
    matrix: &OfMatrix,
    config: SrsConfig,
) -> Result<f64, ReviewError> {
    // The upstream recursion is OF(n) * (OF(n-1) * …), so keep that multiplication association
    // rather than using a left-fold product whose floating-point rounding can differ.
    let mut value = matrix.get_or_default(1, ease_factor, config);
    for repetition in 2..=repeats {
        value *= matrix.get_or_default(repetition, ease_factor, config);
    }
    if value.is_finite() {
        Ok(value)
    } else {
        Err(ReviewError::NonFiniteResult)
    }
}

/// JavaScript `Math.round(value * 100) / 100`, including its ties-toward-positive-infinity rule.
fn round2(value: f64) -> f64 {
    ((value * 100.0) + 0.5).floor() / 100.0
}

impl fmt::Display for ReviewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScore(score) => write!(formatter, "review score {score} is outside 0–5"),
            Self::NonFiniteValue { field, value } => {
                write!(formatter, "{field} must be finite, got {value}")
            }
            Self::InvalidInitialInterval(value) => write!(
                formatter,
                "the initial SM-5 interval must be positive and finite, got {value}"
            ),
            Self::InvalidLearningFraction(value) => write!(
                formatter,
                "the SM-5 learning fraction must be strictly between 0 and 1, got {value}"
            ),
            Self::RepeatsOverflow => formatter.write_str("card-repeats cannot be incremented"),
            Self::NonFiniteResult => formatter.write_str("SM-5 produced a non-finite value"),
            Self::ScheduleOverflow => {
                formatter.write_str("the next review schedule is outside the timestamp range")
            }
        }
    }
}

impl std::error::Error for ReviewError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        "2026-12-08T12:00:00Z".parse().expect("timestamp")
    }

    #[test]
    fn due_matches_new_missing_past_present_and_future_states() {
        let now = now();
        assert!(ReviewState::default().is_due_at(now));
        for (repeats, schedule, due) in [
            (0, Some(now), true),
            (1, None, true),
            (1, Some(now), false),
            (2, Some(now), false),
        ] {
            assert_eq!(
                ReviewState::new(-1.0, repeats, 2.5, schedule)
                    .expect("state")
                    .is_due_at(now),
                due
            );
        }
        let past = "2026-12-08T11:59:59.999999999Z".parse().expect("past");
        let future = "2026-12-08T12:00:00.000000001Z".parse().expect("future");
        assert!(ReviewState::new(1.0, 1, 2.5, Some(past))
            .expect("past state")
            .is_due_at(now));
        assert!(!ReviewState::new(1.0, 1, 2.5, Some(future))
            .expect("future state")
            .is_due_at(now));
    }

    #[test]
    fn first_success_uses_the_initial_interval_and_learns_the_of_entry() {
        let outcome = ReviewState::default()
            .review(5, &OfMatrix::default(), SrsConfig::default(), now())
            .expect("review");
        assert_eq!(outcome.last_interval(), 4.0);
        assert_eq!(outcome.repeats(), 1);
        assert_eq!(outcome.ease_factor(), 2.6);
        assert_eq!(outcome.last_reviewed(), now());
        assert_eq!(outcome.last_score(), 5);
        assert_eq!(
            outcome.next_schedule(),
            "2026-12-12T12:00:00Z".parse().expect("schedule")
        );
        assert_eq!(outcome.of_matrix().factor(0, 2.5), Some(4.14));
    }

    #[test]
    fn failure_preserves_ease_but_still_updates_the_matrix_and_schedules_tomorrow() {
        let outcome = ReviewState::default()
            .review(1, &OfMatrix::default(), SrsConfig::default(), now())
            .expect("failed review");
        assert_eq!(outcome.last_interval(), -1.0);
        assert_eq!(outcome.repeats(), 1);
        assert_eq!(outcome.ease_factor(), 2.5);
        assert_eq!(
            outcome.next_schedule(),
            "2026-12-09T00:00:00Z".parse().expect("tomorrow")
        );
        assert_eq!(outcome.of_matrix().factor(0, 2.5), Some(3.58));
    }

    #[test]
    fn failures_schedule_local_midnight_even_across_a_clock_change() {
        let now: Timestamp = "2026-03-08T05:30:00Z".parse().expect("review time");
        let zone = TimeZone::get("America/New_York").expect("zone");
        for score in 0..3 {
            let outcome = ReviewState::default()
                .review_in_zone(
                    score,
                    &OfMatrix::default(),
                    SrsConfig::default(),
                    now,
                    &zone,
                )
                .expect("failed review");
            assert_eq!(
                outcome.next_schedule(),
                "2026-03-09T04:00:00Z".parse().expect("local midnight")
            );
        }
    }

    #[test]
    fn later_repetitions_multiply_the_of_entries_and_round_like_logseq() {
        let mut matrix = OfMatrix::default();
        matrix.set(2, 2.5, 1.8).expect("old second factor");
        matrix.set(2, 2.36, 1.5).expect("next second factor");
        matrix.set(1, 2.36, 3.0).expect("first factor");
        let outcome = ReviewState::new(9.0, 2, 2.5, None)
            .expect("state")
            .review(3, &matrix, SrsConfig::default(), now())
            .expect("review");
        assert_eq!(outcome.last_interval(), 4.5);
        assert_eq!(outcome.repeats(), 3);
        assert_eq!(outcome.ease_factor(), 2.36);
        assert_eq!(outcome.of_matrix().factor(2, 2.5), Some(1.74));
        assert_eq!(
            outcome.next_schedule(),
            "2026-12-13T00:00:00Z".parse().expect("schedule")
        );

        let config = SrsConfig::new(4.123, 0.5).expect("custom config");
        let rounded = ReviewState::default()
            .review(5, &OfMatrix::default(), config, now())
            .expect("rounded review");
        assert_eq!(rounded.last_interval(), 4.12);
        assert_eq!(rounded.of_matrix().factor(0, 2.5), Some(4.27));
    }

    #[test]
    fn a_fractional_hour_is_truncated_from_the_schedule_but_not_the_interval() {
        let outcome = ReviewState::new(4.0, 2, 2.5, None)
            .expect("state")
            .review(3, &OfMatrix::default(), SrsConfig::default(), now())
            .expect("review");
        assert_eq!(outcome.last_interval(), 9.44);
        assert_eq!(
            outcome.next_schedule(),
            "2026-12-17T22:00:00Z".parse().expect("schedule")
        );
    }

    #[test]
    fn ease_has_a_floor_and_matrix_entries_replace_by_numeric_key() {
        let outcome = ReviewState::new(4.0, 2, 1.3, None)
            .expect("state")
            .review(3, &OfMatrix::default(), SrsConfig::default(), now())
            .expect("review");
        assert_eq!(outcome.ease_factor(), 1.3);

        let mut matrix = OfMatrix::default();
        matrix.set(2, 2.5, 1.2).expect("insert");
        matrix.set(2, 2.50, 1.4).expect("replace");
        assert_eq!(matrix.len(), 1);
        assert_eq!(matrix.factor(2, 2.5), Some(1.4));
    }

    #[test]
    fn invalid_inputs_and_overflow_are_errors() {
        assert_eq!(
            ReviewState::default().review(6, &OfMatrix::default(), SrsConfig::default(), now()),
            Err(ReviewError::InvalidScore(6))
        );
        assert!(SrsConfig::new(0.0, 0.5).is_err());
        assert!(SrsConfig::new(4.0, 1.0).is_err());
        assert!(ReviewState::new(f64::NAN, 0, 2.5, None).is_err());
        assert_eq!(
            ReviewState::from_optional(Some(f64::NAN), None, Some(f64::INFINITY), None),
            ReviewState::default()
        );
        assert!(ReviewState::new(-1.0, u64::MAX, 2.5, None)
            .expect("state")
            .review(5, &OfMatrix::default(), SrsConfig::default(), now())
            .is_err());
    }
}
