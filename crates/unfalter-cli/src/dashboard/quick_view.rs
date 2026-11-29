#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::sample_activity;

/// A short foreground reading for the desktop notification-area panel.
#[derive(serde::Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct QuickActivity {
    pub cpu_percent: Option<f64>,
    pub gpu_percent: Option<f64>,
    pub memory_available_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub battery_percent: Option<u8>,
    pub battery_present: Option<bool>,
    pub power_source: Option<&'static str>,
    pub logical_processors: Option<u32>,
    pub uptime_seconds: u64,
}
