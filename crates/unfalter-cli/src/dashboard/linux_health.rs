//! Read-only Linux kernel and firmware diagnostics for the desktop.

use serde::Serialize;

#[cfg(target_os = "linux")]
mod native;
#[cfg(target_os = "linux")]
pub(super) use native::root_filesystem;
#[cfg(target_os = "linux")]
pub use native::sample_linux_health;

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct LinuxHealth {
    pub cpu_pressure_percent: Option<f64>,
    pub memory_pressure_percent: Option<f64>,
    pub io_pressure_percent: Option<f64>,
    pub memory: Option<LinuxMemory>,
    pub swap: Option<LinuxMemory>,
    pub zram: Option<LinuxZram>,
    pub temperature_c: Option<f64>,
    pub temperature_source: Option<String>,
    pub power_profile: Option<String>,
    pub cpu_governor: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct LinuxMemory {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct LinuxZram {
    pub swap_devices: u32,
    pub original_bytes: Option<u64>,
    pub resident_bytes: Option<u64>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct LinuxFilesystem {
    pub name: String,
    pub discard: Option<&'static str>,
}
