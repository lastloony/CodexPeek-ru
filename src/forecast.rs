use std::{
    cmp::Ordering,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::{UsageSample, UsageWindow};

/// Represents the fixed v1 baseline applied to usage depletion forecasting.
///
/// The polling interval can only be specified by the caller, while the sample size, observation
/// period, increase rate, and minimum speed criteria are fixed in v1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForecastPolicy {
    refresh_interval: Duration,
}

impl ForecastPolicy {
    /// Represents the minimum number of samples required for forecasting.
    pub const MINIMUM_SAMPLES: usize = 3;
    /// Represents the minimum observation period required for forecasting.
    pub const MINIMUM_OBSERVATION_SPAN: Duration = Duration::from_secs(30 * 60);
    /// Represents the minimum total usage increase rate (percentage points) considered as activity.
    pub const MINIMUM_TOTAL_RISE: f64 = 1.0;
    /// Represents the maximum decrease (percentage points) smoothed by rounding or server delay.
    pub const NOISE_DECREASE: f64 = 1.0;
    /// Represents the minimum hourly usage increase rate (percentage points) used to display the
    /// forecast.
    pub const MINIMUM_HOURLY_RATE: f64 = 0.05;
    /// Represents the maximum number of samples used in the Theil-Sen slope calculation.
    pub const MAX_SAMPLES: usize = 32;
    /// Represents the minimum sample interval used to prevent a single sample from dominating the
    /// slope median.
    pub const MINIMUM_SLOPE_SPAN: Duration = Duration::from_secs(30 * 60);

    /// Generates a ForecastPolicy using the specified polling interval.
    ///
    /// `refresh_interval` is used only to calculate the freshness limit of the last successful
    /// forecast. If it is set to 0 seconds, a minimum freshness limit of 10 minutes is applied.
    pub const fn new(refresh_interval: Duration) -> Self {
        Self { refresh_interval }
    }

    /// This function generates a v1 policy using the specified polling interval.
    pub const fn with_refresh_interval(refresh_interval: Duration) -> Self {
        Self::new(refresh_interval)
    }

    /// This function returns the duration for which the last successful forecast is considered
    /// stale.
    pub fn stale_after(self) -> Duration {
        self.refresh_interval
            .checked_mul(2)
            .unwrap_or(Duration::MAX)
            .max(Duration::from_secs(10 * 60))
    }
}

impl Default for ForecastPolicy {
    /// This function generates a v1 policy with a default polling interval of 5 minutes.
    fn default() -> Self {
        Self::new(Duration::from_secs(5 * 60))
    }
}

/// This indicates the reason why a forecast could not be created, due to insufficient observations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForecastCollectionReason {
    /// The number of valid samples is less than three for the same initialization interval.
    TooFewSamples,
    /// The sample count is sufficient, but the observation span from the first sample to the last
    /// sample is shorter than 30 minutes.
    ObservationSpanTooShort,
}

/// This enum represents the forecast quality, categorized by sample count, observation duration,
/// and rise.
///
/// This value is not a statistical probability or guaranteed level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForecastQuality {
    /// This represents a forecast that only meets the minimum criteria.
    Low,
    /// This represents a forecast that meets five samples, one hour, and a 2 percentage point rise.
    Medium,
    /// This represents a forecast that meets eight samples, two hours, and a 5 percentage point
    /// rise.
    High,
}

/// This is the consumption pace level relative to the speed that can maintain the limit until the
/// next initialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsumptionPaceLevel {
    /// This indicates that the current speed is slower than half the initial depletion rate.
    Comfortable,
    /// This indicates that the current speed can withstand the initialization before it is tight.
    Normal,
    /// This indicates that the current speed will deplete the limit before initialization.
    Fast,
}

/// This is a validated observation metric needed for the user to understand the consumption pace.
///
/// All percentages are percentage points derived from the utilization provided by the app-server,
/// without including token counts or account identification information.
#[derive(Clone, Debug, PartialEq)]
pub struct ConsumptionPaceMetrics {
    /// This is the consumption pace level based on the risk of depletion before initialization.
    pub level: ConsumptionPaceLevel,
    /// This is the number of samples used in the current continuous observation interval.
    pub sample_count: usize,
    /// This is the observation time from the first sample to the last sample.
    pub observation_span: Duration,
    /// This is the total increase in usage within the observation interval.
    pub total_rise: f64,
    /// This is the hourly consumption rate calculated using the Theil-Sen median slope.
    pub hourly_rate: f64,
    /// This is the maximum hourly consumption rate that can be maintained until the next
    /// initialization, based on the current remaining balance.
    pub safe_hourly_rate: f64,
    /// The estimated usage at the next reset point, based on the current speed.
    pub expected_remaining_percent_at_reset: f64,
}

/// The `ConsumptionPaceAssessment` enum provides consumption rate analysis for the user.
#[derive(Clone, Debug, PartialEq)]
pub enum ConsumptionPaceAssessment {
    /// Insufficient sample size or observation time, requiring further speed measurements.
    Measuring {
        /// The number of samples in the current continuous observation interval.
        sample_count: usize,
        /// The observation span (duration) of the current continuous observation interval.
        observation_span: Duration,
    },
    /// The observation was sufficient, but there was no significant increase in usage, so the speed
    /// could not be calculated.
    InsufficientActivity,
    /// The initialization criteria consumption rate and observation metrics were calculated.
    Ready(ConsumptionPaceMetrics),
    /// The current usage is already at 100%.
    Exhausted,
    /// The speed cannot be determined due to initialization timing, freshness, or input validation
    /// issues.
    Unavailable,
}

/// A forecast of consumable usage is calculated.
#[derive(Clone, Debug, PartialEq)]
pub struct Forecast {
    /// The hourly rate increase (in percentage points) calculated using the Theil-Sen median.
    pub hourly_rate: f64,
    /// The time at which the usage is expected to exhaust, 100%.
    pub exhaustion_at: SystemTime,
    /// Indicates whether the usage will be exhausted before the next reset, `None` if the
    /// initialization timing is missing or has passed.
    pub exhausts_before_reset: Option<bool>,
    /// The expected usage at the next reset point, `None` if the initialization timing is missing.
    pub expected_used_percent_at_reset: Option<f64>,
    /// The expected remaining usage at the next reset point, `None` if the initialization timing is
    /// missing.
    pub expected_remaining_percent_at_reset: Option<f64>,
    /// The number of samples used in the current continuous interval for calculating the actual
    /// slope.
    pub sample_count: usize,
    /// The observation period (duration) used in the current continuous interval for calculating
    /// the actual slope.
    pub observation_span: Duration,
    /// A quality metric defined solely based on sample count, observation period, and rate of
    /// increase.
    pub quality: ForecastQuality,
}

/// The `ForecastResult` enum represents the results of a pure predictive calculation.
#[derive(Clone, Debug, PartialEq)]
pub enum ForecastResult {
    /// Collecting additional valid current interval samples is required.
    Collecting {
        /// The number of samples remaining after purification in the current initialization
        /// interval.
        sample_count: usize,
        /// The observation span (duration) between the first and last samples.
        observation_span: Duration,
        /// The specific reason for needing to collect more samples.
        reason: ForecastCollectionReason,
    },
    /// Insufficient activity: The sample count was sufficient, but the observed usage increase was
    /// too small.
    InsufficientActivity,
    /// An available depletion forecast is displayed.
    ForecastAvailable(Forecast),
    /// Current usage has already exceeded 100%.
    AlreadyExhausted,
    /// The caller's specified state or the last successful retrieval is outdated.
    Stale,
    /// The validation for the current window or sample stream has failed for SAFETY.
    Invalid,
}

/// The depletion forecast and consumption rate evaluation are calculated from the same cleansed
/// sample.
#[derive(Clone, Debug, PartialEq)]
pub struct ForecastAnalysis {
    /// The depletion forecast result is applied directly from the existing policy.
    pub forecast: ForecastResult,
    /// The consumption rate evaluation is based on depletion risk before the next initialization.
    pub pace: ConsumptionPaceAssessment,
}

/// A pure engine that calculates depletion forecasts using only stored samples to compute usage
/// depletion visualization.
#[derive(Clone, Copy, Debug, Default)]
pub struct ForecastEngine;

impl ForecastEngine {
    /// Calculates the forecast and consumption rate from samples in the current window and similar
    /// profile/window/initialization interval.
    ///
    /// ``now`` and ``last_success_at`` are injected by the caller, and this method does not use
    /// system time or I/O. Mixed profiles or windows, invalid current windows are rejected as
    /// ``Invalid``, and individual damaged samples are safely excluded.
    pub fn calculate(
        samples: &[UsageSample],
        current_window: &UsageWindow,
        last_success_at: SystemTime,
        now: SystemTime,
        stale: bool,
        policy: &ForecastPolicy,
    ) -> ForecastResult {
        Self::analyze(samples, current_window, last_success_at, now, stale, policy).forecast
    }

    /// Calculates the forecast and consumption rate together from samples in the current window and
    /// similar profile/window/initialization interval.
    ///
    /// Sample cleansing and gradient calculation are performed only once. Existing depletion
    /// forecasts maintain the v1 minimum increase amount and speed criteria, but the consumption
    /// rate evaluation classifies low activity with a sample of 3 and a 30-minute observation as
    /// ``Comfortable``. Invalid or outdated inputs return a safe unavailability status for both
    /// results.
    pub fn analyze(
        samples: &[UsageSample],
        current_window: &UsageWindow,
        last_success_at: SystemTime,
        now: SystemTime,
        stale: bool,
        policy: &ForecastPolicy,
    ) -> ForecastAnalysis {
        if !valid_current_window(current_window) || after_epoch(now).is_none() {
            return ForecastAnalysis {
                forecast: ForecastResult::Invalid,
                pace: ConsumptionPaceAssessment::Unavailable,
            };
        }
        if stale || is_stale(last_success_at, now, *policy) {
            return ForecastAnalysis {
                forecast: ForecastResult::Stale,
                pace: ConsumptionPaceAssessment::Unavailable,
            };
        }
        if current_window.used_percent >= 100.0 {
            return ForecastAnalysis {
                forecast: ForecastResult::AlreadyExhausted,
                pace: ConsumptionPaceAssessment::Exhausted,
            };
        }
        if !single_stream(samples, current_window) {
            return ForecastAnalysis {
                forecast: ForecastResult::Invalid,
                pace: ConsumptionPaceAssessment::Unavailable,
            };
        }

        let mut selected: Vec<_> = samples
            .iter()
            .filter(|sample| valid_sample(sample, now))
            .filter(|sample| sample.resets_at() == current_window.resets_at)
            .map(|sample| Point {
                observed_at: sample.observed_at(),
                used_percent: sample.used_percent(),
            })
            .collect();
        // Samples at the same timestamp are sorted to avoid dependency on input order when large
        // usage values are left.
        selected.sort_by(|left, right| {
            left.observed_at.cmp(&right.observed_at).then_with(|| {
                right
                    .used_percent
                    .partial_cmp(&left.used_percent)
                    .unwrap_or(Ordering::Equal)
            })
        });
        selected.dedup_by_key(|point| point.observed_at);
        if selected.len() > ForecastPolicy::MAX_SAMPLES {
            selected.drain(..selected.len() - ForecastPolicy::MAX_SAMPLES);
        }

        let segment = current_segment(selected);
        let sample_count = segment.len();
        let observation_span = span(&segment);
        let rise = segment
            .last()
            .map(|last| last.used_percent - segment[0].used_percent)
            .unwrap_or_default();
        let hourly_rate = if sample_count >= ForecastPolicy::MINIMUM_SAMPLES
            && observation_span >= ForecastPolicy::MINIMUM_OBSERVATION_SPAN
        {
            theil_sen_hourly_rate(&segment)
        } else {
            None
        };
        let pace = consumption_pace(
            current_window.resets_at,
            now,
            current_window.used_percent,
            sample_count,
            observation_span,
            rise,
            hourly_rate,
        );
        let forecast = forecast_result(
            current_window,
            now,
            sample_count,
            observation_span,
            rise,
            hourly_rate,
        );

        ForecastAnalysis { forecast, pace }
    }
}

fn consumption_pace(
    reset: Option<SystemTime>,
    now: SystemTime,
    current_used_percent: f64,
    sample_count: usize,
    observation_span: Duration,
    rise: f64,
    hourly_rate: Option<f64>,
) -> ConsumptionPaceAssessment {
    let Some(reset) = reset.filter(|reset| *reset > now) else {
        return ConsumptionPaceAssessment::Unavailable;
    };
    if sample_count < ForecastPolicy::MINIMUM_SAMPLES
        || observation_span < ForecastPolicy::MINIMUM_OBSERVATION_SPAN
    {
        return ConsumptionPaceAssessment::Measuring {
            sample_count,
            observation_span,
        };
    }
    let Some(hourly_rate) = hourly_rate.filter(|rate| rate.is_finite()) else {
        return ConsumptionPaceAssessment::InsufficientActivity;
    };
    if !rise.is_finite() {
        return ConsumptionPaceAssessment::Unavailable;
    }

    let hourly_rate = hourly_rate.max(0.0);
    if hourly_rate < ForecastPolicy::MINIMUM_HOURLY_RATE {
        return ConsumptionPaceAssessment::InsufficientActivity;
    }
    let hours_until_reset = reset.duration_since(now).unwrap_or_default().as_secs_f64() / 3_600.0;
    let remaining = (100.0 - current_used_percent).max(0.0);
    let safe_hourly_rate = remaining / hours_until_reset;
    if !safe_hourly_rate.is_finite() || safe_hourly_rate <= 0.0 {
        return ConsumptionPaceAssessment::Exhausted;
    }
    let ratio = hourly_rate / safe_hourly_rate;
    let level = if ratio >= 1.0 {
        ConsumptionPaceLevel::Fast
    } else if ratio >= 0.5 {
        ConsumptionPaceLevel::Normal
    } else {
        ConsumptionPaceLevel::Comfortable
    };
    let expected_remaining_percent_at_reset =
        (100.0 - (current_used_percent + hourly_rate * hours_until_reset)).clamp(0.0, 100.0);

    ConsumptionPaceAssessment::Ready(ConsumptionPaceMetrics {
        level,
        sample_count,
        observation_span,
        total_rise: rise.max(0.0),
        hourly_rate,
        safe_hourly_rate,
        expected_remaining_percent_at_reset,
    })
}

fn forecast_result(
    current_window: &UsageWindow,
    now: SystemTime,
    sample_count: usize,
    observation_span: Duration,
    rise: f64,
    hourly_rate: Option<f64>,
) -> ForecastResult {
    if sample_count < ForecastPolicy::MINIMUM_SAMPLES {
        return ForecastResult::Collecting {
            sample_count,
            observation_span,
            reason: ForecastCollectionReason::TooFewSamples,
        };
    }
    if observation_span < ForecastPolicy::MINIMUM_OBSERVATION_SPAN {
        return ForecastResult::Collecting {
            sample_count,
            observation_span,
            reason: ForecastCollectionReason::ObservationSpanTooShort,
        };
    }
    if !rise.is_finite() || rise < ForecastPolicy::MINIMUM_TOTAL_RISE {
        return ForecastResult::InsufficientActivity;
    }
    let Some(hourly_rate) = hourly_rate else {
        return ForecastResult::InsufficientActivity;
    };
    if !hourly_rate.is_finite() || hourly_rate < ForecastPolicy::MINIMUM_HOURLY_RATE {
        return ForecastResult::InsufficientActivity;
    }

    let seconds_to_exhaustion = (100.0 - current_window.used_percent) * 3_600.0 / hourly_rate;
    let Some(until_exhaustion) = duration_from_seconds(seconds_to_exhaustion) else {
        return ForecastResult::Invalid;
    };
    let Some(exhaustion_at) = now.checked_add(until_exhaustion) else {
        return ForecastResult::Invalid;
    };
    let (
        exhausts_before_reset,
        expected_used_percent_at_reset,
        expected_remaining_percent_at_reset,
    ) = reset_estimate(
        current_window.resets_at,
        now,
        current_window.used_percent,
        hourly_rate,
        exhaustion_at,
    );

    ForecastResult::ForecastAvailable(Forecast {
        hourly_rate,
        exhaustion_at,
        exhausts_before_reset,
        expected_used_percent_at_reset,
        expected_remaining_percent_at_reset,
        sample_count,
        observation_span,
        quality: quality(sample_count, observation_span, rise),
    })
}

#[derive(Clone, Copy)]
struct Point {
    observed_at: SystemTime,
    used_percent: f64,
}

fn valid_current_window(current_window: &UsageWindow) -> bool {
    current_window.used_percent.is_finite()
        && current_window.used_percent >= 0.0
        && !current_window.used_percent.is_sign_negative()
        && current_window
            .resets_at
            .is_none_or(|reset| after_epoch(reset).is_some())
}

fn single_stream(samples: &[UsageSample], current_window: &UsageWindow) -> bool {
    let Some(first) = samples.first() else {
        return true;
    };
    samples.iter().all(|sample| {
        sample.profile_id() == first.profile_id() && sample.window_kind() == current_window.kind
    })
}

fn valid_sample(sample: &UsageSample, now: SystemTime) -> bool {
    sample.used_percent().is_finite()
        && sample.used_percent() >= 0.0
        && !sample.used_percent().is_sign_negative()
        && after_epoch(sample.observed_at()).is_some()
        && sample.observed_at() <= now
        && sample
            .resets_at()
            .is_none_or(|reset| after_epoch(reset).is_some() && reset >= sample.observed_at())
}

fn after_epoch(time: SystemTime) -> Option<Duration> {
    time.duration_since(UNIX_EPOCH).ok()
}

fn is_stale(last_success_at: SystemTime, now: SystemTime, policy: ForecastPolicy) -> bool {
    now.duration_since(last_success_at)
        .map_or(true, |age| age > policy.stale_after())
}

fn current_segment(points: Vec<Point>) -> Vec<Point> {
    let mut segment = Vec::with_capacity(points.len());
    let mut running_max = None::<f64>;
    for mut point in points {
        match running_max {
            None => {
                running_max = Some(point.used_percent);
                segment.push(point);
            }
            Some(maximum) if point.used_percent >= maximum => {
                running_max = Some(point.used_percent);
                segment.push(point);
            }
            Some(maximum) if maximum - point.used_percent <= ForecastPolicy::NOISE_DECREASE => {
                point.used_percent = maximum;
                segment.push(point);
            }
            Some(_) => {
                segment.clear();
                running_max = Some(point.used_percent);
                segment.push(point);
            }
        }
    }
    segment
}

fn span(points: &[Point]) -> Duration {
    match (points.first(), points.last()) {
        (Some(first), Some(last)) => last
            .observed_at
            .duration_since(first.observed_at)
            .unwrap_or_default(),
        _ => Duration::ZERO,
    }
}

fn theil_sen_hourly_rate(points: &[Point]) -> Option<f64> {
    let mut slopes =
        Vec::with_capacity(points.len().saturating_mul(points.len().saturating_sub(1)) / 2);
    for (index, earlier) in points.iter().enumerate() {
        for later in &points[index + 1..] {
            let elapsed = later.observed_at.duration_since(earlier.observed_at).ok()?;
            if elapsed < ForecastPolicy::MINIMUM_SLOPE_SPAN {
                continue;
            }
            let slope =
                (later.used_percent - earlier.used_percent) / elapsed.as_secs_f64() * 3_600.0;
            if slope.is_finite() {
                slopes.push(slope);
            }
        }
    }
    if slopes.is_empty() {
        return None;
    }
    slopes.sort_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal));
    let middle = slopes.len() / 2;
    Some(if slopes.len() % 2 == 0 {
        (slopes[middle - 1] + slopes[middle]) / 2.0
    } else {
        slopes[middle]
    })
}

fn duration_from_seconds(seconds: f64) -> Option<Duration> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    Duration::try_from_secs_f64(seconds).ok()
}

fn reset_estimate(
    reset: Option<SystemTime>,
    now: SystemTime,
    current_used_percent: f64,
    hourly_rate: f64,
    exhaustion_at: SystemTime,
) -> (Option<bool>, Option<f64>, Option<f64>) {
    let Some(reset) = reset.filter(|reset| *reset > now) else {
        return (None, None, None);
    };
    let elapsed_hours = reset.duration_since(now).unwrap_or_default().as_secs_f64() / 3_600.0;
    let projected = (100.0_f64).min((current_used_percent + hourly_rate * elapsed_hours).max(0.0));
    let expected_used = if projected.is_finite() {
        projected
    } else {
        100.0
    };
    (
        Some(exhaustion_at <= reset),
        Some(expected_used),
        Some((100.0 - expected_used).max(0.0)),
    )
}

fn quality(sample_count: usize, observation_span: Duration, rise: f64) -> ForecastQuality {
    if sample_count >= 8 && observation_span >= Duration::from_secs(2 * 60 * 60) && rise >= 5.0 {
        ForecastQuality::High
    } else if sample_count >= 5 && observation_span >= Duration::from_secs(60 * 60) && rise >= 2.0 {
        ForecastQuality::Medium
    } else {
        ForecastQuality::Low
    }
}
