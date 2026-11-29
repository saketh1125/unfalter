use std::collections::HashMap;

use serde::Serialize;

use super::SlowdownSample;

/// Observed telemetry for one capture, including peaks from its sampled top-five process lists.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SlowdownSummary {
    pub metrics: Vec<SlowdownMetric>,
    pub processes: Vec<SlowdownProcessPeak>,
    pub process_sample_count: u32,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SlowdownMetric {
    pub metric: SlowdownMetricId,
    pub median: Option<f64>,
    pub sample_count: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub enum SlowdownMetricId {
    CpuPercent,
    AvailableMemoryBytes,
    CommitPercent,
    PagesInputPerSec,
    SwapPagesInPerSec,
    MemoryPressurePercent,
    IoPressurePercent,
    DiskReadLatencyMs,
    DiskWriteLatencyMs,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SlowdownProcessPeak {
    pub name: String,
    pub peak_cpu_percent: f64,
}

/// Compute per-metric interval medians and rank the observed named processes by individual peak.
pub fn summarize(samples: &[SlowdownSample]) -> SlowdownSummary {
    use SlowdownMetricId::*;

    let metrics = [
        CpuPercent,
        AvailableMemoryBytes,
        CommitPercent,
        PagesInputPerSec,
        SwapPagesInPerSec,
        MemoryPressurePercent,
        IoPressurePercent,
        DiskReadLatencyMs,
        DiskWriteLatencyMs,
    ]
    .into_iter()
    .map(|metric| {
        let mut values: Vec<_> = samples
            .iter()
            .filter_map(|sample| match metric {
                CpuPercent => sample.cpu_percent.filter(valid_percent),
                AvailableMemoryBytes => sample.available_memory_bytes,
                CommitPercent => commit_percent(sample),
                PagesInputPerSec => sample.pages_input_per_sec,
                SwapPagesInPerSec => sample.swap_pages_in_per_sec,
                MemoryPressurePercent => sample.memory_pressure_percent.filter(valid_percent),
                IoPressurePercent => sample.io_pressure_percent.filter(valid_percent),
                DiskReadLatencyMs => sample.disk_read_latency_ms,
                DiskWriteLatencyMs => sample.disk_write_latency_ms,
            })
            .filter(|value| value.is_finite() && *value >= 0.0)
            .collect();
        values.sort_unstable_by(f64::total_cmp);
        let count = values.len();
        let median = values
            .get(count / 2)
            .map(|&upper| values[(count - 1) / 2].midpoint(upper));
        SlowdownMetric {
            metric,
            median,
            sample_count: u32::try_from(count).unwrap_or(u32::MAX),
        }
    })
    .collect();

    let mut peaks = HashMap::<&str, f64>::new();
    let mut process_sample_count = 0u32;
    for processes in samples
        .iter()
        .filter_map(|sample| sample.top_processes.as_ref())
    {
        process_sample_count = process_sample_count.saturating_add(1);
        for process in processes.iter().take(5) {
            let Some(name) = process
                .name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
            else {
                continue;
            };
            if valid_percent(&process.cpu_percent) {
                let peak = peaks.entry(name).or_insert(process.cpu_percent);
                *peak = peak.max(process.cpu_percent);
            }
        }
    }
    let mut peaks: Vec<_> = peaks.into_iter().collect();
    peaks.sort_unstable_by(|(name_a, peak_a), (name_b, peak_b)| {
        peak_b.total_cmp(peak_a).then_with(|| name_a.cmp(name_b))
    });
    let processes = peaks
        .into_iter()
        .take(6)
        .map(|(name, peak_cpu_percent)| SlowdownProcessPeak {
            name: name.to_owned(),
            peak_cpu_percent,
        })
        .collect();

    SlowdownSummary {
        metrics,
        processes,
        process_sample_count,
    }
}

fn valid_percent(value: &f64) -> bool {
    (0.0..=100.0).contains(value)
}

fn commit_percent(sample: &SlowdownSample) -> Option<f64> {
    let (used, limit) = sample
        .committed_memory_bytes
        .zip(sample.commit_limit_bytes)?;
    (limit.is_finite() && limit > 0.0 && (0.0..=limit).contains(&used))
        .then(|| used / limit * 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::slowdown::SlowdownProcess;

    fn sample() -> SlowdownSample {
        SlowdownSample {
            elapsed_ms: 1000,
            interval_ms: 1000,
            cpu_percent: None,
            available_memory_bytes: None,
            committed_memory_bytes: None,
            commit_limit_bytes: None,
            pages_input_per_sec: None,
            swap_pages_in_per_sec: None,
            memory_pressure_percent: None,
            io_pressure_percent: None,
            disk_read_latency_ms: None,
            disk_write_latency_ms: None,
            top_processes: None,
        }
    }

    fn measurement(summary: &SlowdownSummary, id: SlowdownMetricId) -> (Option<f64>, u32) {
        let metric = summary
            .metrics
            .iter()
            .find(|metric| metric.metric == id)
            .unwrap();
        (metric.median, metric.sample_count)
    }

    #[test]
    fn missing_measurements_do_not_change_readable_zeroes() {
        let summary = summarize(&[
            sample(),
            SlowdownSample {
                cpu_percent: Some(0.0),
                available_memory_bytes: Some(0.0),
                committed_memory_bytes: Some(0.0),
                commit_limit_bytes: Some(100.0),
                pages_input_per_sec: Some(0.0),
                ..sample()
            },
            SlowdownSample {
                cpu_percent: Some(20.0),
                ..sample()
            },
        ]);

        use SlowdownMetricId::*;
        assert_eq!(measurement(&summary, CpuPercent), (Some(10.0), 2));
        for id in [AvailableMemoryBytes, CommitPercent, PagesInputPerSec] {
            assert_eq!(measurement(&summary, id), (Some(0.0), 1));
        }
        assert_eq!(measurement(&summary, DiskReadLatencyMs), (None, 0));
    }

    #[test]
    fn each_metric_excludes_its_own_invalid_and_missing_intervals() {
        let summary = summarize(&[
            SlowdownSample {
                cpu_percent: Some(101.0),
                available_memory_bytes: Some(f64::NAN),
                committed_memory_bytes: Some(2.0),
                commit_limit_bytes: Some(1.0),
                pages_input_per_sec: Some(-1.0),
                disk_read_latency_ms: Some(f64::INFINITY),
                disk_write_latency_ms: Some(0.0),
                ..sample()
            },
            SlowdownSample {
                committed_memory_bytes: Some(0.0),
                commit_limit_bytes: Some(0.0),
                disk_read_latency_ms: Some(4.0),
                ..sample()
            },
            SlowdownSample {
                committed_memory_bytes: Some(1.0),
                commit_limit_bytes: Some(4.0),
                disk_write_latency_ms: Some(-1.0),
                ..sample()
            },
            SlowdownSample {
                committed_memory_bytes: Some(900.0),
                commit_limit_bytes: Some(1200.0),
                disk_read_latency_ms: Some(8.0),
                disk_write_latency_ms: Some(2.0),
                ..sample()
            },
        ]);

        use SlowdownMetricId::*;
        for id in [CpuPercent, AvailableMemoryBytes, PagesInputPerSec] {
            assert_eq!(measurement(&summary, id), (None, 0));
        }
        assert_eq!(measurement(&summary, CommitPercent), (Some(50.0), 2));
        assert_eq!(measurement(&summary, DiskReadLatencyMs), (Some(6.0), 2));
        assert_eq!(measurement(&summary, DiskWriteLatencyMs), (Some(1.0), 2));
    }

    #[test]
    fn linux_pressure_and_swap_remain_distinct_from_windows_paging() {
        let summary = summarize(&[
            SlowdownSample {
                swap_pages_in_per_sec: Some(0.0),
                memory_pressure_percent: Some(25.0),
                io_pressure_percent: Some(101.0),
                ..sample()
            },
            SlowdownSample {
                swap_pages_in_per_sec: Some(4.0),
                io_pressure_percent: Some(10.0),
                ..sample()
            },
        ]);
        use SlowdownMetricId::*;
        assert_eq!(measurement(&summary, PagesInputPerSec), (None, 0));
        assert_eq!(measurement(&summary, SwapPagesInPerSec), (Some(2.0), 2));
        assert_eq!(
            measurement(&summary, MemoryPressurePercent),
            (Some(25.0), 1)
        );
        assert_eq!(measurement(&summary, IoPressurePercent), (Some(10.0), 1));
    }

    #[test]
    fn ranks_six_exact_names_by_individual_peak_and_counts_readable_process_intervals() {
        let process = |pid, name: Option<&str>, cpu_percent| SlowdownProcess {
            pid,
            name: name.map(str::to_owned),
            cpu_percent,
        };
        let summary = summarize(&[
            sample(),
            SlowdownSample {
                top_processes: Some(vec![]),
                ..sample()
            },
            SlowdownSample {
                top_processes: Some(vec![
                    process(1, None, 99.0),
                    process(2, Some("app.exe"), 20.0),
                    process(3, Some("app.exe"), 18.0),
                    process(4, Some("z.exe"), 5.0),
                    process(5, Some("d.exe"), 5.0),
                ]),
                ..sample()
            },
            SlowdownSample {
                top_processes: Some(vec![
                    process(6, Some("App.exe"), 22.0),
                    process(2, Some("app.exe"), 21.0),
                    process(7, Some("a.exe"), 5.0),
                    process(8, Some("b.exe"), 5.0),
                    process(9, Some("c.exe"), 5.0),
                ]),
                ..sample()
            },
        ]);

        assert_eq!(summary.process_sample_count, 3);
        assert_eq!(
            summary
                .processes
                .iter()
                .map(|peak| (peak.name.as_str(), peak.peak_cpu_percent))
                .collect::<Vec<_>>(),
            [
                ("App.exe", 22.0),
                ("app.exe", 21.0),
                ("a.exe", 5.0),
                ("b.exe", 5.0),
                ("c.exe", 5.0),
                ("d.exe", 5.0)
            ]
        );
    }
}
