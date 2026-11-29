//! Desktop access to saved Machine Checks and the current-context CPU reference.

use std::collections::BTreeSet;

use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use unfalter_core::baseline::{ThermalCoverage, WorkloadSpec};
use unfalter_core::{BATTERY_METRIC, Observation, Quality, VOLUME_METRIC};

use crate::store::{self, Collector, Error};
use crate::{CheckStatus, MachineCheck, history, platform};

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SnapshotHistory {
    pub snapshots: Vec<SnapshotSummary>,
    pub cpu_reference: Option<CpuReference>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SnapshotSummary {
    pub run_id: String,
    pub sampled_at_utc: String,
    pub can_compare: bool,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct CpuReference {
    pub reference_version: u32,
    pub median_ms: f64,
    pub threshold_percent: f64,
    pub validated_at_utc: String,
    pub thermal_coverage: &'static str,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SnapshotComparison {
    pub earlier_sampled_at_utc: String,
    pub current_sampled_at_utc: String,
    pub metrics: Vec<SnapshotMetric>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SnapshotMetricId {
    StorageAvailable,
    BatteryCapacity,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SnapshotMetric {
    pub metric: SnapshotMetricId,
    pub entity_id: String,
    pub earlier: Option<SnapshotReading>,
    pub current: Option<SnapshotReading>,
    pub change_ratio: Option<f64>,
    pub comparison_note: Option<&'static str>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SnapshotReading {
    pub ratio: Option<f64>,
    pub quality: Quality,
}

/// Read a bounded list of saved scans without opening a writer or running a benchmark.
pub fn read(sampled_at_utc: Option<&str>) -> Result<SnapshotHistory, &'static str> {
    let current = sampled_at_utc.map(parse_time).transpose()?;
    let mut runs = store::recent_runs().map_err(store_message)?;
    runs.sort_by_cached_key(|(id, sampled)| (parse_time(sampled).ok(), *id));
    let snapshots = runs
        .into_iter()
        .rev()
        .map(|(id, sampled_at_utc)| SnapshotSummary {
            run_id: id.to_string(),
            can_compare: current
                .zip(parse_time(&sampled_at_utc).ok())
                .is_some_and(|(current, earlier)| earlier < current),
            sampled_at_utc,
        })
        .collect();
    let workload = WorkloadSpec::quick_cpu();
    let context = platform::benchmark_context(&workload, None);
    let baseline = store::read_baseline_assessment(&context.key, workload.metric_kind)
        .map_err(store_message)?;
    let cpu_reference = baseline.active_reference.map(|reference| CpuReference {
        reference_version: reference.reference_version,
        median_ms: reference.median_ms,
        threshold_percent: reference.threshold_fraction * 100.0,
        validated_at_utc: reference.validated_at_utc,
        thermal_coverage: match reference.thermal_coverage {
            ThermalCoverage::Full => "full",
            ThermalCoverage::Partial => "partial",
            ThermalCoverage::Unknown => "unknown",
        },
    });
    Ok(SnapshotHistory {
        snapshots,
        cpu_reference,
    })
}

/// Save the exact light evidence of an existing scan using the shared collection lock.
pub fn save(check: &MachineCheck) -> Result<(), &'static str> {
    if matches!(check.status, CheckStatus::Error) {
        return Err("Run a check with usable readings before saving a snapshot.");
    }
    let sampled = parse_time(check.sampled_at_utc())?;
    Collector::acquire()
        .and_then(|collector| {
            collector.save_snapshot(
                check.sampled_at_utc(),
                sampled.unix_timestamp(),
                &check.data,
            )
        })
        .map_err(store_message)?;
    Ok(())
}

/// Compare shared battery and storage evidence with a strictly earlier saved scan.
pub fn compare(
    check: &MachineCheck,
    earlier_run_id: &str,
) -> Result<SnapshotComparison, &'static str> {
    let run_id = earlier_run_id
        .parse::<i64>()
        .ok()
        .filter(|&id| id > 0)
        .ok_or("Choose a saved snapshot to compare.")?;
    let earlier = store::read_run(run_id).map_err(|error| match error {
        Error::NoHistory => "That snapshot is no longer in local history.",
        _ => store_message(error),
    })?;
    if parse_time(&earlier.sampled_at_utc)? >= parse_time(check.sampled_at_utc())? {
        return Err("Choose a snapshot taken before the current scan.");
    }
    Ok(SnapshotComparison {
        earlier_sampled_at_utc: earlier.sampled_at_utc,
        current_sampled_at_utc: check.sampled_at_utc().into(),
        metrics: compare_readings(&earlier.data.observations, &check.data.observations),
    })
}

fn compare_readings(earlier: &[Observation], current: &[Observation]) -> Vec<SnapshotMetric> {
    let mut metrics = Vec::new();
    for metric_id in [VOLUME_METRIC, BATTERY_METRIC] {
        let earlier: Vec<_> = earlier
            .iter()
            .filter(|item| item.metric_id == metric_id)
            .collect();
        let current: Vec<_> = current
            .iter()
            .filter(|item| item.metric_id == metric_id)
            .collect();
        let entities: BTreeSet<_> = earlier
            .iter()
            .chain(&current)
            .map(|item| item.entity_id.as_str())
            .collect();
        let battery = metric_id == BATTERY_METRIC;
        let ambiguous_batteries = battery && (earlier.len() > 1 || current.len() > 1);
        for entity in entities {
            let before = earlier
                .iter()
                .copied()
                .find(|item| item.entity_id == entity);
            let after = current
                .iter()
                .copied()
                .find(|item| item.entity_id == entity);
            let (change_ratio, comparison_note) = change(before, after, ambiguous_batteries);
            metrics.push(SnapshotMetric {
                metric: if battery {
                    SnapshotMetricId::BatteryCapacity
                } else {
                    SnapshotMetricId::StorageAvailable
                },
                entity_id: entity.into(),
                earlier: before.map(reading),
                current: after.map(reading),
                change_ratio,
                comparison_note,
            });
        }
    }
    metrics
}

fn reading(observation: &Observation) -> SnapshotReading {
    SnapshotReading {
        ratio: observation.value.filter(|value| {
            observation.quality == Quality::Valid
                && observation.unit == "ratio"
                && value.is_finite()
        }),
        quality: observation.quality,
    }
}

fn change(
    before: Option<&Observation>,
    after: Option<&Observation>,
    ambiguous_batteries: bool,
) -> (Option<f64>, Option<&'static str>) {
    let readings = before.zip(after).and_then(|(before, after)| {
        reading(before)
            .ratio
            .zip(reading(after).ratio)
            .map(|(old, new)| (before, after, old, new))
    });
    let Some((before, after, old, new)) = readings else {
        return (None, Some("A usable reading is required in both scans."));
    };
    if ambiguous_batteries {
        return (
            None,
            Some(
                "Multiple batteries were reported. Saved readings use position numbers, so individual batteries cannot be matched.",
            ),
        );
    }
    if before.source != after.source
        || before.input_unit.is_none()
        || before.input_unit != after.input_unit
        || before.denominator.is_none_or(|value| value == 0)
        || before.denominator != after.denominator
    {
        return (
            None,
            Some("The measurement source, units, or reference capacity changed."),
        );
    }
    (Some(new - old), None)
}

fn parse_time(value: &str) -> Result<OffsetDateTime, &'static str> {
    OffsetDateTime::parse(value, &Rfc3339).map_err(|_| "A snapshot has an invalid timestamp.")
}

fn store_message(error: Error) -> &'static str {
    history::store_failure(&error).1.message
}

#[cfg(test)]
mod tests {
    use super::*;
    use unfalter_core::{BatteryReading, BatteryUnit, ProbeError, VolumeReading};

    #[test]
    fn storage_change_requires_a_matching_usable_reading() {
        let volume = |available_bytes, capacity_bytes| {
            Observation::volume(
                Ok(VolumeReading {
                    available_bytes,
                    capacity_bytes,
                }),
                "test",
                String::new(),
            )
        };
        let before = [volume(25, 100)];
        let current = [volume(50, 100)];
        assert_eq!(
            compare_readings(&before, &current)[0].change_ratio,
            Some(0.25)
        );
        assert_eq!(
            compare_readings(&before, &[volume(50, 200)])[0].change_ratio,
            None
        );
        let denied = Observation::volume(
            Err(ProbeError::new(Quality::Denied, "denied")),
            "test",
            String::new(),
        );
        let result = &compare_readings(&before, &[denied])[0];
        assert_eq!(result.change_ratio, None);
        assert_eq!(result.current.as_ref().unwrap().quality, Quality::Denied);
    }

    #[test]
    fn multiple_battery_positions_do_not_produce_device_deltas() {
        let battery = |index, full_charge| {
            Observation::battery(
                index,
                Ok(BatteryReading {
                    full_charge,
                    design: 100,
                    unit: BatteryUnit::MilliwattHours,
                }),
                "test",
                String::new(),
            )
        };
        let earlier = [battery(1, 80), battery(2, 70)];
        let current = [battery(1, 70), battery(2, 80)];
        let result = compare_readings(&earlier, &current);
        assert_eq!(result.len(), 2);
        assert!(result.iter().all(|metric| metric.change_ratio.is_none()));
    }
}
