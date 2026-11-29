use std::io;
use std::sync::atomic::AtomicBool;

use serde::Serialize;

#[cfg(windows)]
mod windows;

/// A bounded foreground capture. All elapsed times are relative to its start.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct SlowdownCapture {
    pub elapsed_ms: u32,
    pub sample_count: u32,
    pub samples: Vec<SlowdownSample>,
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

/// Record a short Windows telemetry window in memory. Cancellation discards the readings.
pub fn record_slowdown(cancel: &AtomicBool) -> io::Result<SlowdownCapture> {
    #[cfg(windows)]
    return windows::record(cancel);

    #[cfg(not(windows))]
    {
        let _ = cancel;
        Err(io::ErrorKind::Unsupported.into())
    }
}
