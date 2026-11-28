//! Pure CPU workload, baseline maturity, comparability, and regression rules.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::{Capability, Quality};

pub const QUICK_CPU_WORKLOAD_ID: &str = "cpu.quick";
pub const QUICK_CPU_WORKLOAD_VERSION: u32 = 1;
pub const QUICK_CPU_CONFIG_ID: &str = "fixed-mix-150m-v1";
pub const QUICK_CPU_ROUNDS: u64 = 150_000_000;
pub const QUICK_CPU_SEED: u64 = 0x9E37_79B9_7F4A_7C15;
pub const QUICK_CPU_CHECK_INTERVAL: u64 = 65_536;

pub const REPEATS_REQUIRED: usize = 5;
pub const MIN_VALIDATED_SESSIONS: usize = 3;
pub const MIN_REGRESSION_SESSIONS: usize = 3;
pub const STREAK_EXPIRY_DAYS: i64 = 30;
pub const MAX_CONTEXT_RUNS: usize = 20;
pub const REPEAT_SET_BUDGET_MS: u64 = 30_000;
pub const CALIBRATION_BUDGET_MS: u64 = 600_000;
pub const TEMPERATURE_BAND_C: f64 = 5.0;
pub const THERMAL_SAFETY_LIMIT_C: f64 = 95.0;
pub const MAX_ELIGIBLE_BACKGROUND_LOAD: f64 = 0.35;
pub const HEAVY_CONTENTION_ABORT_LOAD: f64 = 0.70;
pub const MIN_PILOT_THRESHOLD_FRACTION: f64 = 0.10;
pub const MAD_SIGMA_MULTIPLIER: f64 = 3.0;
pub const MAD_SCALE_FACTOR: f64 = 1.4826;

pub const CPU_REGRESSION_RULE_ID: &str = "CPU-001";
pub const CPU_REGRESSION_RULE_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkTier {
    Quick,
    Standard,
    Deep,
}

impl BenchmarkTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Standard => "standard",
            Self::Deep => "deep",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricKind {
    Latency,
    Throughput,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct WorkloadSpec {
    pub id: Cow<'static, str>,
    pub version: u32,
    pub config_id: Cow<'static, str>,
    pub tier: BenchmarkTier,
    pub metric_kind: MetricKind,
    pub unit: Cow<'static, str>,
    pub repeats_required: usize,
    pub repeat_set_budget_ms: u64,
    pub calibration_budget_ms: u64,
}

impl WorkloadSpec {
    pub const fn quick_cpu() -> Self {
        Self {
            id: Cow::Borrowed(QUICK_CPU_WORKLOAD_ID),
            version: QUICK_CPU_WORKLOAD_VERSION,
            config_id: Cow::Borrowed(QUICK_CPU_CONFIG_ID),
            tier: BenchmarkTier::Quick,
            metric_kind: MetricKind::Latency,
            unit: Cow::Borrowed("ms"),
            repeats_required: REPEATS_REQUIRED,
            repeat_set_budget_ms: REPEAT_SET_BUDGET_MS,
            calibration_budget_ms: CALIBRATION_BUDGET_MS,
        }
    }
}

/// Deterministic fixed single-thread CPU kernel for quick calibration and evaluation.
/// Checks `should_abort` periodically so cancellation and safety limits respond promptly.
pub fn run_quick_cpu_repeat(
    seed: u64,
    rounds: u64,
    mut should_abort: impl FnMut() -> bool,
) -> Option<u64> {
    let mut state = seed | 1;
    let mut acc = 0x517C_C1B7_2722_0A95_u64;
    let mut remaining = rounds;
    while remaining > 0 {
        if should_abort() {
            return None;
        }
        let chunk = remaining.min(QUICK_CPU_CHECK_INTERVAL);
        for _ in 0..chunk {
            // SplitMix64 + bit rotation keeps integer ALUs busy without allocation or branches.
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            acc = acc.rotate_left(13) ^ z;
        }
        remaining -= chunk;
    }
    Some(std::hint::black_box(acc))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerState {
    Ac,
    Battery,
    Unknown,
}

impl PowerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ac => "ac",
            Self::Battery => "battery",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheMode {
    NotApplicable,
    Buffered,
    Direct,
}

impl CacheMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotApplicable => "not_applicable",
            Self::Buffered => "buffered",
            Self::Direct => "direct",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct TemperatureReading {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_c: Option<f64>,
    pub quality: Quality,
    pub capability: Capability,
    pub source: Cow<'static, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Cow<'static, str>>,
}

impl TemperatureReading {
    pub fn valid(value_c: f64, source: &'static str) -> Self {
        if value_c.is_finite() && (-50.0..=150.0).contains(&value_c) {
            Self {
                value_c: Some(value_c),
                quality: Quality::Valid,
                capability: Quality::Valid.into(),
                source: Cow::Borrowed(source),
                reason: None,
            }
        } else {
            Self::missing(Quality::Invalid, source, "invalid_temperature_reading")
        }
    }

    pub fn missing(quality: Quality, source: &'static str, reason: &'static str) -> Self {
        let normalized_quality = if quality == Quality::Valid {
            Quality::Unavailable
        } else {
            quality
        };
        Self {
            value_c: None,
            quality: normalized_quality,
            capability: normalized_quality.into(),
            source: Cow::Borrowed(source),
            reason: Some(Cow::Borrowed(reason)),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Deserialize, Serialize)]
pub struct BaselineKey {
    pub hardware_epoch: String,
    pub workload_id: String,
    pub workload_version: u32,
    pub config_id: String,
    pub os_family: String,
    pub power_source: PowerState,
    pub profile: String,
    pub cache_mode: CacheMode,
}

impl BaselineKey {
    /// Stable canonical identifier used for SQLite indexing and baseline grouping.
    pub fn canonical_id(&self) -> String {
        format!(
            "{}|{}|v{}|{}|{}|{}|{}|{}",
            self.hardware_epoch,
            self.workload_id,
            self.workload_version,
            self.config_id,
            self.os_family,
            self.power_source.as_str(),
            self.profile,
            self.cache_mode.as_str(),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct SessionContext {
    pub key: BaselineKey,
    pub os_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver_version: Option<String>,
    pub temperature: TemperatureReading,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_cpu_busy: Option<f64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRole {
    Calibration,
    Evaluation,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOutcome {
    Completed,
    Aborted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IneligibilityReason {
    Aborted,
    IncompleteRepeats,
    UnavailablePowerSource,
    UnavailableHardwareEpoch,
    UnavailableBackgroundLoad,
    HighBackgroundLoad,
    TemperatureOutOfBand,
    DuplicateUtcDate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThermalCoverage {
    Full,
    Partial,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BaselineMaturity {
    Uncalibrated,
    Provisional,
    Validated,
    Superseded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

impl Confidence {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "LOW",
            Self::Medium => "MEDIUM",
            Self::High => "HIGH",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FindingLifecycle {
    Open,
    Unverified,
    Resolved,
}

impl FindingLifecycle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Unverified => "UNVERIFIED",
            Self::Resolved => "RESOLVED",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct SessionStats {
    pub repeats_ms: Vec<f64>,
    pub median_ms: f64,
    pub scaled_mad_ms: f64,
    pub variability_ratio: f64,
    pub min_ms: f64,
    pub max_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct RecordedSession {
    pub session_id: i64,
    pub role: SessionRole,
    pub outcome: SessionOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abort_reason: Option<String>,
    pub candidate_version: u32,
    pub sampled_at_utc: String,
    pub utc_date: String,
    pub context: SessionContext,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<SessionStats>,
    pub eligible_context: bool,
    pub counts_toward_baseline: bool,
    pub ineligibility_reasons: Vec<IneligibilityReason>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct FrozenReference {
    pub reference_version: u32,
    pub key: BaselineKey,
    pub maturity: BaselineMaturity,
    pub median_ms: f64,
    pub scaled_mad_ms: f64,
    pub threshold_fraction: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_temp_c: Option<f64>,
    pub thermal_coverage: ThermalCoverage,
    pub supporting_session_ids: Vec<i64>,
    pub supporting_dates: Vec<String>,
    pub validated_at_utc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_at_utc: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct CandidateProgress {
    pub candidate_version: u32,
    pub maturity: BaselineMaturity,
    pub supporting_session_ids: Vec<i64>,
    pub supporting_dates: Vec<String>,
    pub sessions_completed: usize,
    pub sessions_required: usize,
    pub thermal_coverage: ThermalCoverage,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ComparableRunSummary {
    pub session_id: i64,
    pub sampled_at_utc: String,
    pub utc_date: String,
    pub median_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degradation_fraction: Option<f64>,
    pub degraded_above_threshold: bool,
    pub counts_toward_streak: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct RegressionFinding {
    pub rule_id: Cow<'static, str>,
    pub rule_version: u32,
    pub class: Cow<'static, str>,
    pub entity_id: String,
    pub evidence_ids: Vec<String>,
    pub observed_at_utc: String,
    pub severity: Cow<'static, str>,
    pub confidence: Confidence,
    pub state: FindingLifecycle,
    pub summary: String,
    pub next_step: Cow<'static, str>,
    pub alternatives: Cow<'static, str>,
    pub reference_version: u32,
    pub reference_median_ms: f64,
    pub reference_scaled_mad_ms: f64,
    pub observed_median_ms: f64,
    pub degradation_fraction: f64,
    pub threshold_fraction: f64,
    pub supporting_session_ids: Vec<i64>,
    pub confirming_session_ids: Vec<i64>,
    pub thermal_coverage: ThermalCoverage,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct BaselineAssessment {
    pub key: BaselineKey,
    pub maturity: BaselineMaturity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_reference: Option<FrozenReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_candidate: Option<CandidateProgress>,
    pub superseded_versions: Vec<u32>,
    pub degraded_streak: usize,
    pub streak_dates: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_eligible_eval_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_eval_session_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_degradation_fraction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finding: Option<RegressionFinding>,
    pub recent_comparable_runs: Vec<ComparableRunSummary>,
}

/// Pure UTC calendar date (`YYYY-MM-DD`) supporting exact day-difference arithmetic.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct UtcDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl UtcDate {
    pub fn parse_rfc3339_prefix(timestamp: &str) -> Option<Self> {
        let date_part = timestamp.get(..10)?;
        let mut parts = date_part.split('-');
        let year: i32 = parts.next()?.parse().ok()?;
        let month: u8 = parts.next()?.parse().ok()?;
        let day: u8 = parts.next()?.parse().ok()?;
        if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        let max_day = days_in_month(year, month);
        if day > max_day {
            return None;
        }
        Some(Self { year, month, day })
    }

    pub fn days_since(self, earlier: Self) -> i64 {
        self.days_from_civil() - earlier.days_from_civil()
    }

    /// Howard Hinnant's civil-from-days algorithm (Gregorian proleptic calendar).
    fn days_from_civil(self) -> i64 {
        let y = i64::from(self.year) - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let m = i64::from(self.month);
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(self.day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }
}

fn days_in_month(year: i32, month: u8) -> u8 {
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

/// Computes exact median and scaled MAD (`1.4826 * MAD`) for five valid positive repeats.
pub fn compute_session_stats(repeats_ms: &[f64]) -> Result<SessionStats, &'static str> {
    if repeats_ms.len() != REPEATS_REQUIRED {
        return Err("calibration requires exactly five valid repeats");
    }
    if repeats_ms
        .iter()
        .any(|value| !value.is_finite() || *value <= 0.0)
    {
        return Err("repeat durations must be finite and positive");
    }
    let median_ms = median_of_slice(repeats_ms).ok_or("invalid repeat durations")?;
    let scaled_mad_ms = scaled_mad(repeats_ms, median_ms).ok_or("invalid repeat variability")?;
    let variability_ratio = scaled_mad_ms / median_ms;
    let min_ms = repeats_ms.iter().copied().fold(f64::INFINITY, f64::min);
    let max_ms = repeats_ms.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Ok(SessionStats {
        repeats_ms: repeats_ms.to_vec(),
        median_ms,
        scaled_mad_ms,
        variability_ratio,
        min_ms,
        max_ms,
    })
}

pub fn median_of_slice(values: &[f64]) -> Option<f64> {
    if values.is_empty() || values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) * 0.5)
    }
}

pub fn scaled_mad(values: &[f64], center: f64) -> Option<f64> {
    if values.is_empty() || !center.is_finite() {
        return None;
    }
    let deviations: Vec<f64> = values.iter().map(|value| (value - center).abs()).collect();
    median_of_slice(&deviations).map(|mad| MAD_SCALE_FACTOR * mad)
}

pub fn threshold_fraction(reference_median: f64, reference_scaled_mad: f64) -> Option<f64> {
    if !reference_median.is_finite()
        || reference_median <= 0.0
        || !reference_scaled_mad.is_finite()
        || reference_scaled_mad < 0.0
    {
        return None;
    }
    Some(
        MIN_PILOT_THRESHOLD_FRACTION
            .max(MAD_SIGMA_MULTIPLIER * reference_scaled_mad / reference_median),
    )
}

pub fn degradation_fraction(
    metric_kind: MetricKind,
    reference_median: f64,
    observed_median: f64,
) -> Option<f64> {
    if !reference_median.is_finite()
        || reference_median <= 0.0
        || !observed_median.is_finite()
        || observed_median <= 0.0
    {
        return None;
    }
    let fraction = match metric_kind {
        MetricKind::Latency => (observed_median - reference_median) / reference_median,
        MetricKind::Throughput => (reference_median - observed_median) / reference_median,
    };
    fraction.is_finite().then_some(fraction)
}

pub fn evaluate_context_eligibility(
    outcome: SessionOutcome,
    repeats_len: usize,
    context: &SessionContext,
    active_ref_temp_c: Option<f64>,
) -> Vec<IneligibilityReason> {
    let mut reasons = Vec::new();
    if outcome != SessionOutcome::Completed {
        reasons.push(IneligibilityReason::Aborted);
    }
    if repeats_len != REPEATS_REQUIRED {
        reasons.push(IneligibilityReason::IncompleteRepeats);
    }
    if context.key.power_source == PowerState::Unknown {
        reasons.push(IneligibilityReason::UnavailablePowerSource);
    }
    if context.key.hardware_epoch.is_empty() || context.key.hardware_epoch.ends_with(":unknown") {
        reasons.push(IneligibilityReason::UnavailableHardwareEpoch);
    }
    match context.background_cpu_busy {
        None => reasons.push(IneligibilityReason::UnavailableBackgroundLoad),
        Some(load) if !load.is_finite() || load < 0.0 => {
            reasons.push(IneligibilityReason::UnavailableBackgroundLoad);
        }
        Some(load) if load > MAX_ELIGIBLE_BACKGROUND_LOAD => {
            reasons.push(IneligibilityReason::HighBackgroundLoad);
        }
        Some(_) => {}
    }
    if let (Some(ref_temp), Some(temp)) = (active_ref_temp_c, context.temperature.value_c)
        && context.temperature.quality == Quality::Valid
        && (temp - ref_temp).abs() > TEMPERATURE_BAND_C
    {
        reasons.push(IneligibilityReason::TemperatureOutOfBand);
    }
    reasons
}

pub fn thermal_coverage<'a>(
    temps: impl IntoIterator<Item = &'a TemperatureReading>,
) -> ThermalCoverage {
    let mut total = 0usize;
    let mut valid = 0usize;
    for reading in temps {
        total += 1;
        if reading.quality == Quality::Valid && reading.value_c.is_some() {
            valid += 1;
        }
    }
    if total == 0 || valid == 0 {
        ThermalCoverage::Unknown
    } else if valid == total {
        ThermalCoverage::Full
    } else {
        ThermalCoverage::Partial
    }
}

/// Evaluates all stored references and sessions for a single `BaselineKey` into the current
/// maturity state, active frozen reference, active recalibration candidate, and `CPU-001` status.
pub fn assess_baseline(
    key: &BaselineKey,
    metric_kind: MetricKind,
    sessions: &[RecordedSession],
    references: &[FrozenReference],
) -> BaselineAssessment {
    let mut active_reference: Option<FrozenReference> = references
        .iter()
        .filter(|reference| {
            reference.key == *key && reference.maturity == BaselineMaturity::Validated
        })
        .max_by_key(|reference| reference.reference_version)
        .cloned();

    let mut superseded_versions: Vec<u32> = references
        .iter()
        .filter(|reference| {
            reference.key == *key && reference.maturity == BaselineMaturity::Superseded
        })
        .map(|reference| reference.reference_version)
        .collect();
    superseded_versions.sort_unstable();
    superseded_versions.dedup();

    let next_candidate_version = active_reference
        .as_ref()
        .map(|reference| reference.reference_version + 1)
        .into_iter()
        .chain(
            superseded_versions
                .iter()
                .copied()
                .map(|version| version + 1),
        )
        .max()
        .unwrap_or(1);

    let candidate_version = sessions
        .iter()
        .filter(|session| {
            session.context.key == *key
                && session.role == SessionRole::Calibration
                && session.candidate_version >= next_candidate_version
        })
        .map(|session| session.candidate_version)
        .max()
        .unwrap_or(next_candidate_version);

    let mut candidate_sessions: Vec<&RecordedSession> = sessions
        .iter()
        .filter(|session| {
            session.context.key == *key
                && session.role == SessionRole::Calibration
                && session.candidate_version == candidate_version
                && session.outcome == SessionOutcome::Completed
                && session.eligible_context
                && session.counts_toward_baseline
                && session.stats.is_some()
        })
        .collect();
    candidate_sessions.sort_by_key(|session| session.session_id);

    // Deduplicate by UTC date (first eligible session per UTC date counts).
    let mut supporting_sessions: Vec<&RecordedSession> = Vec::new();
    for session in candidate_sessions {
        if !supporting_sessions
            .iter()
            .any(|existing| existing.utc_date == session.utc_date)
        {
            supporting_sessions.push(session);
        }
    }

    let mut active_candidate = None;
    if !supporting_sessions.is_empty() {
        let cov = thermal_coverage(
            supporting_sessions
                .iter()
                .map(|session| &session.context.temperature),
        );
        if supporting_sessions.len() >= MIN_VALIDATED_SESSIONS {
            let promoted = &supporting_sessions[..MIN_VALIDATED_SESSIONS];
            let medians: Vec<f64> = promoted
                .iter()
                .filter_map(|session| session.stats.as_ref().map(|s| s.median_ms))
                .collect();
            if let Some(ref_median) = median_of_slice(&medians).filter(|m| *m > 0.0)
                && let Some(ref_mad) = scaled_mad(&medians, ref_median)
                && let Some(threshold) = threshold_fraction(ref_median, ref_mad)
            {
                let temps: Vec<f64> = promoted
                    .iter()
                    .filter_map(|session| {
                        (session.context.temperature.quality == Quality::Valid)
                            .then_some(session.context.temperature.value_c)
                            .flatten()
                    })
                    .collect();
                let reference_temp_c = median_of_slice(&temps);
                let supporting_session_ids: Vec<i64> =
                    promoted.iter().map(|session| session.session_id).collect();
                let supporting_dates: Vec<String> = promoted
                    .iter()
                    .map(|session| session.utc_date.clone())
                    .collect();
                let validated_at_utc = promoted
                    .last()
                    .map(|session| session.sampled_at_utc.clone())
                    .unwrap_or_default();
                if let Some(old_ref) = active_reference.take() {
                    superseded_versions.push(old_ref.reference_version);
                    superseded_versions.sort_unstable();
                    superseded_versions.dedup();
                }
                active_reference = Some(FrozenReference {
                    reference_version: candidate_version,
                    key: key.clone(),
                    maturity: BaselineMaturity::Validated,
                    median_ms: ref_median,
                    scaled_mad_ms: ref_mad,
                    threshold_fraction: threshold,
                    reference_temp_c,
                    thermal_coverage: cov,
                    supporting_session_ids,
                    supporting_dates,
                    validated_at_utc,
                    superseded_at_utc: None,
                });
            }
        } else {
            active_candidate = Some(CandidateProgress {
                candidate_version,
                maturity: BaselineMaturity::Provisional,
                supporting_session_ids: supporting_sessions
                    .iter()
                    .map(|session| session.session_id)
                    .collect(),
                supporting_dates: supporting_sessions
                    .iter()
                    .map(|session| session.utc_date.clone())
                    .collect(),
                sessions_completed: supporting_sessions.len(),
                sessions_required: MIN_VALIDATED_SESSIONS,
                thermal_coverage: cov,
            });
        }
    }

    let maturity = if active_reference.is_some() {
        BaselineMaturity::Validated
    } else if active_candidate.is_some() {
        BaselineMaturity::Provisional
    } else if !superseded_versions.is_empty() {
        BaselineMaturity::Superseded
    } else {
        BaselineMaturity::Uncalibrated
    };

    let mut degraded_streak = 0usize;
    let mut streak_dates: Vec<String> = Vec::new();
    let mut streak_session_ids: Vec<i64> = Vec::new();
    let mut last_eligible_eval_date: Option<String> = None;
    let mut latest_eval_session_id: Option<i64> = None;
    let mut latest_degradation_fraction: Option<f64> = None;
    let mut finding: Option<RegressionFinding> = None;
    let mut recent_comparable_runs = Vec::new();

    if let Some(reference) = &active_reference {
        let min_eval_session_id = reference
            .supporting_session_ids
            .iter()
            .copied()
            .max()
            .unwrap_or(0);
        let mut eval_sessions: Vec<&RecordedSession> = sessions
            .iter()
            .filter(|session| {
                session.context.key == *key
                    && session.role == SessionRole::Evaluation
                    && session.session_id > min_eval_session_id
                    && session.outcome == SessionOutcome::Completed
                    && session.stats.is_some()
            })
            .collect();
        eval_sessions.sort_by_key(|session| session.session_id);

        let mut seen_eval_dates: Vec<String> = Vec::new();
        let mut confirming_sessions: Vec<&RecordedSession> = Vec::new();
        let mut was_ever_open = false;

        for session in eval_sessions {
            let Some(stats) = session.stats.as_ref() else {
                continue;
            };
            let deg = degradation_fraction(metric_kind, reference.median_ms, stats.median_ms);
            let above_threshold = deg.is_some_and(|d| d > reference.threshold_fraction);
            let eligible = session.eligible_context
                && !session
                    .ineligibility_reasons
                    .contains(&IneligibilityReason::TemperatureOutOfBand)
                && match (
                    reference.reference_temp_c,
                    session.context.temperature.value_c,
                ) {
                    (Some(ref_t), Some(t))
                        if session.context.temperature.quality == Quality::Valid =>
                    {
                        (t - ref_t).abs() <= TEMPERATURE_BAND_C
                    }
                    _ => true,
                };

            let first_on_date = eligible && !seen_eval_dates.iter().any(|d| d == &session.utc_date);
            if eligible {
                latest_eval_session_id = Some(session.session_id);
                latest_degradation_fraction = deg;
            }

            recent_comparable_runs.push(ComparableRunSummary {
                session_id: session.session_id,
                sampled_at_utc: session.sampled_at_utc.clone(),
                utc_date: session.utc_date.clone(),
                median_ms: stats.median_ms,
                degradation_fraction: deg,
                degraded_above_threshold: above_threshold,
                counts_toward_streak: first_on_date,
            });

            if !first_on_date {
                continue;
            }
            seen_eval_dates.push(session.utc_date.clone());

            // Check 30-day gap expiration between eligible evaluation sessions.
            if let (Some(prev_str), Some(curr_date)) = (
                last_eligible_eval_date.as_deref(),
                UtcDate::parse_rfc3339_prefix(&session.utc_date),
            ) && let Some(prev_date) = UtcDate::parse_rfc3339_prefix(prev_str)
                && curr_date.days_since(prev_date) > STREAK_EXPIRY_DAYS
                && degraded_streak > 0
            {
                degraded_streak = 0;
                streak_dates.clear();
                streak_session_ids.clear();
                confirming_sessions.clear();
                if let Some(existing) = finding.as_mut()
                    && existing.state == FindingLifecycle::Open
                {
                    existing.state = FindingLifecycle::Unverified;
                }
            }
            last_eligible_eval_date = Some(session.utc_date.clone());

            if above_threshold {
                degraded_streak += 1;
                streak_dates.push(session.utc_date.clone());
                streak_session_ids.push(session.session_id);
                confirming_sessions.push(session);
                if degraded_streak >= MIN_REGRESSION_SESSIONS {
                    was_ever_open = true;
                    let combined_cov = thermal_coverage(
                        confirming_sessions.iter().map(|s| &s.context.temperature),
                    );
                    let overall_cov = match (reference.thermal_coverage, combined_cov) {
                        (ThermalCoverage::Full, ThermalCoverage::Full) => ThermalCoverage::Full,
                        (ThermalCoverage::Unknown, ThermalCoverage::Unknown) => {
                            ThermalCoverage::Unknown
                        }
                        _ => ThermalCoverage::Partial,
                    };
                    let confidence = match overall_cov {
                        ThermalCoverage::Full => Confidence::High,
                        ThermalCoverage::Partial => Confidence::Medium,
                        ThermalCoverage::Unknown => Confidence::Low,
                    };
                    let observed_deg = deg.unwrap_or(0.0);
                    let evidence_ids = confirming_sessions
                        .iter()
                        .map(|s| format!("benchmark-session-{}", s.session_id))
                        .collect();
                    finding = Some(RegressionFinding {
                        rule_id: Cow::Borrowed(CPU_REGRESSION_RULE_ID),
                        rule_version: CPU_REGRESSION_RULE_VERSION,
                        class: Cow::Borrowed("MEASURED_REGRESSION"),
                        entity_id: format!("workload:{}", key.workload_id),
                        evidence_ids,
                        observed_at_utc: session.sampled_at_utc.clone(),
                        severity: Cow::Borrowed("WARNING"),
                        confidence,
                        state: FindingLifecycle::Open,
                        summary: format!(
                            "Quick CPU benchmark median ({:.2} ms) degraded by {:.1}% vs validated reference ({:.2} ms, threshold {:.1}%).",
                            stats.median_ms,
                            observed_deg * 100.0,
                            reference.median_ms,
                            reference.threshold_fraction * 100.0
                        ),
                        next_step: Cow::Borrowed(
                            "Inspect background workload, thermal throttling, power plan, and recent OS or driver changes before taking action.",
                        ),
                        alternatives: Cow::Borrowed(
                            "Temporary thermal constraints, firmware power limits, or unmeasured system updates can alter CPU latency without hardware failure.",
                        ),
                        reference_version: reference.reference_version,
                        reference_median_ms: reference.median_ms,
                        reference_scaled_mad_ms: reference.scaled_mad_ms,
                        observed_median_ms: stats.median_ms,
                        degradation_fraction: observed_deg,
                        threshold_fraction: reference.threshold_fraction,
                        supporting_session_ids: reference.supporting_session_ids.clone(),
                        confirming_session_ids: streak_session_ids.clone(),
                        thermal_coverage: overall_cov,
                    });
                }
            } else {
                degraded_streak = 0;
                streak_dates.clear();
                streak_session_ids.clear();
                confirming_sessions.clear();
                if was_ever_open && let Some(existing) = finding.as_mut() {
                    existing.state = FindingLifecycle::Resolved;
                    existing.observed_at_utc = session.sampled_at_utc.clone();
                    existing.observed_median_ms = stats.median_ms;
                    existing.degradation_fraction = deg.unwrap_or(0.0);
                }
            }
        }

        if recent_comparable_runs.len() > MAX_CONTEXT_RUNS {
            let drain_count = recent_comparable_runs.len() - MAX_CONTEXT_RUNS;
            recent_comparable_runs.drain(0..drain_count);
        }
    }

    BaselineAssessment {
        key: key.clone(),
        maturity,
        active_reference,
        active_candidate,
        superseded_versions,
        degraded_streak,
        streak_dates,
        last_eligible_eval_date,
        latest_eval_session_id,
        latest_degradation_fraction,
        finding,
        recent_comparable_runs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key(power: PowerState) -> BaselineKey {
        BaselineKey {
            hardware_epoch: "x86_64:8:test-cpu".into(),
            workload_id: QUICK_CPU_WORKLOAD_ID.into(),
            workload_version: QUICK_CPU_WORKLOAD_VERSION,
            config_id: QUICK_CPU_CONFIG_ID.into(),
            os_family: "windows".into(),
            power_source: power,
            profile: "balanced".into(),
            cache_mode: CacheMode::NotApplicable,
        }
    }

    fn test_context(key: BaselineKey, temp: Option<f64>, load: Option<f64>) -> SessionContext {
        SessionContext {
            key,
            os_version: "Windows 11 26200".into(),
            driver_version: None,
            temperature: match temp {
                Some(c) => TemperatureReading::valid(c, "fixture.thermal"),
                None => TemperatureReading::missing(
                    Quality::Unsupported,
                    "fixture.thermal",
                    "no_thermal_sensor",
                ),
            },
            background_cpu_busy: load,
        }
    }

    fn make_session(
        id: i64,
        role: SessionRole,
        candidate_version: u32,
        date: &str,
        repeats: &[f64],
        temp: Option<f64>,
        load: Option<f64>,
    ) -> RecordedSession {
        let key = test_key(PowerState::Ac);
        let ctx = test_context(key, temp, load);
        let stats = compute_session_stats(repeats).ok();
        let reasons =
            evaluate_context_eligibility(SessionOutcome::Completed, repeats.len(), &ctx, None);
        let eligible_context = reasons.is_empty();
        RecordedSession {
            session_id: id,
            role,
            outcome: SessionOutcome::Completed,
            abort_reason: None,
            candidate_version,
            sampled_at_utc: format!("{date}T12:00:00Z"),
            utc_date: date.into(),
            context: ctx,
            stats,
            eligible_context,
            counts_toward_baseline: eligible_context,
            ineligibility_reasons: reasons,
        }
    }

    #[test]
    fn quick_cpu_step_is_deterministic_and_cancellable() {
        let a = run_quick_cpu_repeat(QUICK_CPU_SEED, 100_000, || false).unwrap();
        let b = run_quick_cpu_repeat(QUICK_CPU_SEED, 100_000, || false).unwrap();
        assert_eq!(a, b);
        let mut checks = 0u32;
        let cancelled = run_quick_cpu_repeat(QUICK_CPU_SEED, 200_000, || {
            checks += 1;
            checks >= 2
        });
        assert!(cancelled.is_none());
    }

    #[test]
    fn utc_date_computes_exact_day_gaps_across_months_and_leap_years() {
        let jan31 = UtcDate::parse_rfc3339_prefix("2026-01-31T08:00:00Z").unwrap();
        let mar02 = UtcDate::parse_rfc3339_prefix("2026-03-02T08:00:00Z").unwrap();
        assert_eq!(mar02.days_since(jan31), 30);
        let mar03 = UtcDate::parse_rfc3339_prefix("2026-03-03").unwrap();
        assert_eq!(mar03.days_since(jan31), 31);
        assert!(UtcDate::parse_rfc3339_prefix("2026-02-29").is_none());
        assert!(UtcDate::parse_rfc3339_prefix("2024-02-29").is_some());
    }

    #[test]
    fn rejects_invalid_and_nonpositive_medians_and_repeats() {
        assert!(compute_session_stats(&[10.0, 10.0, 10.0, 10.0]).is_err());
        assert!(compute_session_stats(&[10.0, 10.0, 0.0, 10.0, 10.0]).is_err());
        assert!(compute_session_stats(&[10.0, 10.0, f64::NAN, 10.0, 10.0]).is_err());
        assert!(degradation_fraction(MetricKind::Latency, 0.0, 12.0).is_none());
        assert!(threshold_fraction(0.0, 1.0).is_none());
    }

    #[test]
    fn baseline_promotes_on_three_dates_confirms_regression_and_resets_on_normal() {
        let key = test_key(PowerState::Ac);
        let s1 = make_session(
            1,
            SessionRole::Calibration,
            1,
            "2026-11-01",
            &[99.0, 100.0, 100.0, 101.0, 102.0],
            Some(55.0),
            Some(0.05),
        );
        let s1_dup = make_session(
            2,
            SessionRole::Calibration,
            1,
            "2026-11-01",
            &[98.0, 99.0, 100.0, 100.0, 101.0],
            Some(55.0),
            Some(0.05),
        );
        let s2 = make_session(
            3,
            SessionRole::Calibration,
            1,
            "2026-11-02",
            &[100.0, 101.0, 101.0, 102.0, 103.0],
            Some(56.0),
            Some(0.04),
        );
        let a1 = assess_baseline(
            &key,
            MetricKind::Latency,
            &[s1.clone(), s1_dup.clone(), s2.clone()],
            &[],
        );
        assert_eq!(a1.maturity, BaselineMaturity::Provisional);
        assert_eq!(a1.active_candidate.as_ref().unwrap().sessions_completed, 2);

        let s3 = make_session(
            4,
            SessionRole::Calibration,
            1,
            "2026-11-03",
            &[99.0, 100.0, 100.0, 100.0, 101.0],
            Some(55.0),
            Some(0.05),
        );
        let a2 = assess_baseline(
            &key,
            MetricKind::Latency,
            &[s1.clone(), s1_dup.clone(), s2.clone(), s3.clone()],
            &[],
        );
        assert_eq!(a2.maturity, BaselineMaturity::Validated);
        let reference = a2.active_reference.clone().unwrap();
        assert_eq!(reference.supporting_session_ids, vec![1, 3, 4]);
        assert!((reference.median_ms - 100.0).abs() < 1e-9);
        assert!((reference.threshold_fraction - 0.10).abs() < 1e-9);

        // Two degraded evaluations + one ineligible (high load) -> streak stays 2, no finding yet.
        let e1 = make_session(
            5,
            SessionRole::Evaluation,
            1,
            "2026-11-04",
            &[120.0; 5],
            Some(56.0),
            Some(0.05),
        );
        let e_ineligible = make_session(
            6,
            SessionRole::Evaluation,
            1,
            "2026-11-05",
            &[100.0; 5],
            Some(55.0),
            Some(0.60),
        );
        let e2 = make_session(
            7,
            SessionRole::Evaluation,
            1,
            "2026-11-06",
            &[122.0; 5],
            Some(56.0),
            Some(0.05),
        );
        let a3 = assess_baseline(
            &key,
            MetricKind::Latency,
            &[
                s1.clone(),
                s1_dup.clone(),
                s2.clone(),
                s3.clone(),
                e1.clone(),
                e_ineligible.clone(),
                e2.clone(),
            ],
            std::slice::from_ref(&reference),
        );
        assert_eq!(a3.degraded_streak, 2);
        assert!(a3.finding.is_none());

        // Third degraded evaluation on a separate UTC date emits OPEN CPU-001.
        let e3 = make_session(
            8,
            SessionRole::Evaluation,
            1,
            "2026-11-07",
            &[125.0; 5],
            Some(55.0),
            Some(0.04),
        );
        let a4 = assess_baseline(
            &key,
            MetricKind::Latency,
            &[
                s1.clone(),
                s1_dup.clone(),
                s2.clone(),
                s3.clone(),
                e1.clone(),
                e_ineligible.clone(),
                e2.clone(),
                e3.clone(),
            ],
            std::slice::from_ref(&reference),
        );
        assert_eq!(a4.degraded_streak, 3);
        let finding = a4.finding.unwrap();
        assert_eq!(finding.rule_id, CPU_REGRESSION_RULE_ID);
        assert_eq!(finding.state, FindingLifecycle::Open);
        assert_eq!(finding.confidence, Confidence::High);

        // Normal evaluation resets streak and resolves finding.
        let e4 = make_session(
            9,
            SessionRole::Evaluation,
            1,
            "2026-11-08",
            &[101.0; 5],
            Some(55.0),
            Some(0.05),
        );
        let a5 = assess_baseline(
            &key,
            MetricKind::Latency,
            &[s1, s1_dup, s2, s3, e1, e_ineligible, e2, e3, e4],
            &[reference],
        );
        assert_eq!(a5.degraded_streak, 0);
        assert_eq!(a5.finding.unwrap().state, FindingLifecycle::Resolved);
    }

    #[test]
    fn streak_expires_after_thirty_days_and_unknown_thermal_lowers_confidence() {
        let key = test_key(PowerState::Ac);
        let c1 = make_session(
            1,
            SessionRole::Calibration,
            1,
            "2026-10-01",
            &[100.0; 5],
            None,
            Some(0.05),
        );
        let c2 = make_session(
            2,
            SessionRole::Calibration,
            1,
            "2026-10-02",
            &[100.0; 5],
            None,
            Some(0.05),
        );
        let c3 = make_session(
            3,
            SessionRole::Calibration,
            1,
            "2026-10-03",
            &[100.0; 5],
            None,
            Some(0.05),
        );
        let base = assess_baseline(
            &key,
            MetricKind::Latency,
            &[c1.clone(), c2.clone(), c3.clone()],
            &[],
        );
        let reference = base.active_reference.unwrap();
        assert_eq!(reference.thermal_coverage, ThermalCoverage::Unknown);

        let e1 = make_session(
            4,
            SessionRole::Evaluation,
            1,
            "2026-10-05",
            &[120.0; 5],
            None,
            Some(0.05),
        );
        let e2 = make_session(
            5,
            SessionRole::Evaluation,
            1,
            "2026-10-06",
            &[120.0; 5],
            None,
            Some(0.05),
        );
        // 31 days later: pending streak of 2 expires before e3 counts as streak 1.
        let e3 = make_session(
            6,
            SessionRole::Evaluation,
            1,
            "2026-11-06",
            &[120.0; 5],
            None,
            Some(0.05),
        );
        let a_gap = assess_baseline(
            &key,
            MetricKind::Latency,
            &[c1.clone(), c2.clone(), c3.clone(), e1, e2, e3.clone()],
            std::slice::from_ref(&reference),
        );
        assert_eq!(a_gap.degraded_streak, 1);
        assert!(a_gap.finding.is_none());

        let e4 = make_session(
            7,
            SessionRole::Evaluation,
            1,
            "2026-11-07",
            &[120.0; 5],
            None,
            Some(0.05),
        );
        let e5 = make_session(
            8,
            SessionRole::Evaluation,
            1,
            "2026-11-08",
            &[120.0; 5],
            None,
            Some(0.05),
        );
        let a_low = assess_baseline(
            &key,
            MetricKind::Latency,
            &[c1, c2, c3, e3, e4, e5],
            &[reference],
        );
        assert_eq!(a_low.finding.unwrap().confidence, Confidence::Low);
    }
}
