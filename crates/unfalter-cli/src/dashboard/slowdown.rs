use std::io;
use std::sync::atomic::AtomicBool;

use serde::Serialize;
#[cfg(any(windows, target_os = "linux", test))]
use unfalter_core::baseline::PowerState;

mod summary;
pub use summary::{
    SlowdownMetric, SlowdownMetricId, SlowdownProcessPeak, SlowdownSummary, summarize,
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

/// A bounded foreground capture. All elapsed times are relative to its start.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SlowdownCapture {
    pub recorded_at_utc: String,
    pub elapsed_ms: u32,
    pub sample_count: u32,
    pub power_source: SlowdownPower,
    pub summary: SlowdownSummary,
    pub samples: Vec<SlowdownSample>,
}

/// The power sources observed over one recording.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub enum SlowdownPower {
    Ac,
    Battery,
    Changed,
    Unknown,
}

#[cfg(any(windows, target_os = "linux", test))]
fn capture_power(states: impl IntoIterator<Item = PowerState>) -> SlowdownPower {
    use PowerState::{Ac, Battery, Unknown};

    let (mut ac, mut battery, mut missing) = (false, false, false);
    for state in states {
        match state {
            Ac => ac = true,
            Battery => battery = true,
            Unknown => missing = true,
        }
    }
    match (ac, battery, missing) {
        (true, true, _) => SlowdownPower::Changed,
        (true, false, false) => SlowdownPower::Ac,
        (false, true, false) => SlowdownPower::Battery,
        _ => SlowdownPower::Unknown,
    }
}

/// Readings from one interval, with unavailable values represented independently.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SlowdownSample {
    pub elapsed_ms: u32,
    pub interval_ms: u32,
    pub cpu_percent: Option<f64>,
    pub available_memory_bytes: Option<f64>,
    pub committed_memory_bytes: Option<f64>,
    pub commit_limit_bytes: Option<f64>,
    pub pages_input_per_sec: Option<f64>,
    pub swap_pages_in_per_sec: Option<f64>,
    pub memory_pressure_percent: Option<f64>,
    pub io_pressure_percent: Option<f64>,
    pub disk_read_latency_ms: Option<f64>,
    pub disk_write_latency_ms: Option<f64>,
    pub top_processes: Option<Vec<SlowdownProcess>>,
}

/// A process ranked by its share of total logical CPU capacity across the interval.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SlowdownProcess {
    pub pid: u32,
    pub name: Option<String>,
    pub cpu_percent: f64,
}

/// Record a short native telemetry window in memory. Cancellation discards the readings.
pub fn record_slowdown(cancel: &AtomicBool) -> io::Result<SlowdownCapture> {
    #[cfg(windows)]
    return windows::record(cancel);

    #[cfg(target_os = "linux")]
    return linux::record(cancel);

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = cancel;
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_power_requires_complete_stable_observations() {
        use PowerState::{Ac, Battery, Unknown};

        assert_eq!(capture_power([Ac, Ac]), SlowdownPower::Ac);
        assert_eq!(capture_power([Battery, Battery]), SlowdownPower::Battery);
        assert_eq!(capture_power([Ac, Unknown]), SlowdownPower::Unknown);
        assert_eq!(
            capture_power([Ac, Unknown, Battery]),
            SlowdownPower::Changed
        );
    }
}
