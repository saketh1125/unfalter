mod windows;

pub use windows::ActivitySampler;

/// A short foreground reading for the desktop notification-area panel.
pub struct QuickActivity {
    pub cpu_percent: Option<f64>,
    pub gpu_percent: Option<f64>,
    pub memory_available_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub volume_free_bytes: Option<u64>,
    pub battery_percent: Option<u8>,
    pub battery_present: Option<bool>,
    pub power_source: Option<&'static str>,
    pub uptime_seconds: u64,
}
