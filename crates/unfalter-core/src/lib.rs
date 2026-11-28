//! Evidence normalization and deterministic rules. Platform I/O lives in the CLI crate.

#![forbid(unsafe_code)]

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

pub mod baseline;
pub mod recovery;

pub type Probe<T> = Result<T, ProbeError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Quality {
    Valid,
    Absent,
    Denied,
    Invalid,
    Unavailable,
    Unsupported,
}

impl Quality {
    pub fn label(self) -> &'static str {
        match self {
            Self::Valid => "VALID",
            Self::Absent => "ABSENT",
            Self::Denied => "DENIED",
            Self::Invalid => "INVALID",
            Self::Unavailable => "UNAVAILABLE",
            Self::Unsupported => "UNSUPPORTED",
        }
    }
}

#[derive(Debug)]
pub struct ProbeError {
    pub quality: Quality,
    pub reason: &'static str,
}

impl ProbeError {
    pub fn new(quality: Quality, reason: &'static str) -> Self {
        Self { quality, reason }
    }
}

pub struct VolumeReading {
    pub available_bytes: u64,
    pub capacity_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryUnit {
    MicrowattHours,
    MicroampHours,
    MilliwattHours,
    Relative,
}

impl BatteryUnit {
    fn label(self) -> &'static str {
        match self {
            Self::MicrowattHours => "microwatt_hours",
            Self::MicroampHours => "microamp_hours",
            Self::MilliwattHours => "milliwatt_hours",
            Self::Relative => "relative_units",
        }
    }
}

pub struct BatteryReading {
    pub full_charge: u64,
    pub design: u64,
    pub unit: BatteryUnit,
}

pub const VOLUME_METRIC: &str = "volume.available_ratio";
pub const BATTERY_METRIC: &str = "battery.full_charge_ratio";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Capability {
    Available,
    RequiresPermission,
    Unsupported,
    Unavailable,
}

impl From<Quality> for Capability {
    fn from(quality: Quality) -> Self {
        match quality {
            Quality::Valid | Quality::Invalid => Self::Available,
            Quality::Denied => Self::RequiresPermission,
            Quality::Unsupported => Self::Unsupported,
            Quality::Absent | Quality::Unavailable => Self::Unavailable,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct Observation {
    pub id: String,
    pub metric_id: Cow<'static, str>,
    pub entity_id: String,
    pub sampled_at_utc: String,
    pub source: Cow<'static, str>,
    pub quality: Quality,
    pub capability: Capability,
    pub unit: Cow<'static, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "desktop-contracts", ts(optional))]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "desktop-contracts", ts(optional))]
    pub numerator: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "desktop-contracts", ts(optional))]
    pub denominator: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "desktop-contracts", ts(optional))]
    pub input_unit: Option<Cow<'static, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "desktop-contracts", ts(optional))]
    pub reason: Option<Cow<'static, str>>,
}

impl Observation {
    pub fn volume(reading: Probe<VolumeReading>, source: &'static str, sampled_at: String) -> Self {
        let counts = reading.and_then(|reading| {
            if reading.capacity_bytes == 0 || reading.available_bytes > reading.capacity_bytes {
                return Err(ProbeError::new(Quality::Invalid, "invalid_volume_capacity"));
            }
            Ok((reading.available_bytes, reading.capacity_bytes, "bytes"))
        });
        Self::ratio(
            VOLUME_METRIC,
            "system-volume".into(),
            source,
            sampled_at,
            counts,
        )
    }

    pub fn battery(
        index: usize,
        reading: Probe<BatteryReading>,
        source: &'static str,
        sampled_at: String,
    ) -> Self {
        let counts = reading.and_then(|reading| {
            if reading.design == 0 {
                return Err(ProbeError::new(
                    Quality::Invalid,
                    "invalid_battery_design_capacity",
                ));
            }
            Ok((reading.full_charge, reading.design, reading.unit.label()))
        });
        Self::ratio(
            BATTERY_METRIC,
            format!("battery-{index}"),
            source,
            sampled_at,
            counts,
        )
    }

    fn ratio(
        metric_id: &'static str,
        entity_id: String,
        source: &'static str,
        sampled_at_utc: String,
        counts: Probe<(u64, u64, &'static str)>,
    ) -> Self {
        let quality = counts
            .as_ref()
            .map_or_else(|error| error.quality, |_| Quality::Valid);
        let mut observation = Self {
            id: format!("{entity_id}:{metric_id}"),
            metric_id: metric_id.into(),
            entity_id,
            sampled_at_utc,
            source: source.into(),
            quality,
            capability: quality.into(),
            unit: "ratio".into(),
            value: None,
            numerator: None,
            denominator: None,
            input_unit: None,
            reason: None,
        };
        match counts {
            Ok((numerator, denominator, unit)) => {
                observation.value = Some(numerator as f64 / denominator as f64);
                observation.numerator = Some(numerator);
                observation.denominator = Some(denominator);
                observation.input_unit = Some(unit.into());
            }
            Err(error) => observation.reason = Some(error.reason.into()),
        }
        observation
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct Finding {
    pub rule_id: &'static str,
    pub rule_version: u32,
    pub class: &'static str,
    pub entity_id: String,
    pub evidence_ids: [String; 1],
    pub observed_at_utc: String,
    pub severity: &'static str,
    pub confidence: &'static str,
    pub state: &'static str,
    pub summary: &'static str,
    pub next_step: &'static str,
    pub alternatives: &'static str,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct CheckData {
    pub observations: Vec<Observation>,
    pub findings: Vec<Finding>,
}

impl CheckData {
    pub fn assess(observations: Vec<Observation>) -> Self {
        let findings = observations.iter().filter_map(system_condition).collect();
        Self {
            observations,
            findings,
        }
    }
}

fn system_condition(observation: &Observation) -> Option<Finding> {
    if observation.quality != Quality::Valid {
        return None;
    }
    let numerator = u128::from(observation.numerator?);
    let denominator = u128::from(observation.denominator?);
    let (rule_id, confidence, summary, next_step, alternatives) = match observation
        .metric_id
        .as_ref()
    {
        VOLUME_METRIC if numerator * 10 <= denominator => (
            "DISK-001",
            "HIGH",
            "The system volume has 10% or less available space.",
            "Review space usage with the operating system's storage tools.",
            "Free space can also be limited by a storage quota.",
        ),
        BATTERY_METRIC if numerator * 5 < denominator * 4 => (
            "BAT-001",
            "MEDIUM",
            "The reported full-charge capacity is below 80% of design capacity.",
            "Check the battery with your manufacturer's diagnostics if runtime has declined.",
            "Battery firmware estimates can vary. Confirm the result before replacing hardware.",
        ),
        _ => return None,
    };
    Some(Finding {
        rule_id,
        rule_version: 1,
        class: "SYSTEM_CONDITION",
        entity_id: observation.entity_id.clone(),
        evidence_ids: [observation.id.clone()],
        observed_at_utc: observation.sampled_at_utc.clone(),
        severity: "WARNING",
        confidence,
        state: "OPEN",
        summary,
        next_step,
        alternatives,
    })
}
