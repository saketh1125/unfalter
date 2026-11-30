use std::time::{Duration, Instant};

use serde::Serialize;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as native;
#[cfg(windows)]
use windows as native;

#[cfg(not(any(windows, target_os = "linux")))]
mod native {
    use super::{Instant, StorageSnapshot};

    pub(super) const SOURCE: &str = "unsupported";

    pub(super) fn probe(_: Instant) -> StorageSnapshot {
        StorageSnapshot::unavailable(SOURCE)
    }
}

const STORAGE_DEADLINE: Duration = Duration::from_secs(4);

/// Local disk inventory and the storage provider's coverage for one refresh.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct StorageSnapshot {
    pub drives: Vec<DriveDetail>,
    pub source: &'static str,
    pub coverage: &'static str,
}

/// Measurements for one drive. Counters the device cannot expose are absent.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct DriveDetail {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub capacity_bytes: Option<u64>,
    pub health: Option<String>,
    pub wear_percent: Option<u64>,
    pub power_on_hours: Option<u64>,
    pub power_cycles: Option<u64>,
    pub temperature_c: Option<i64>,
    pub trim_supported: Option<bool>,
    pub linux: Option<LinuxDriveDetails>,
}

#[derive(Default, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct LinuxDriveDetails {
    pub smart_source: Option<&'static str>,
    pub smart_updated_seconds: Option<u64>,
    pub temperature_source: Option<&'static str>,
    pub spare_percent: Option<u8>,
    pub media_errors: Option<u64>,
    pub unsafe_shutdowns: Option<u64>,
}

impl DriveDetail {
    fn new(id: String, name: String) -> Self {
        Self {
            id,
            name,
            kind: "unknown",
            capacity_bytes: None,
            health: None,
            wear_percent: None,
            power_on_hours: None,
            power_cycles: None,
            temperature_c: None,
            trim_supported: None,
            linux: None,
        }
    }
}

impl StorageSnapshot {
    fn from_drives(
        drives: Vec<DriveDetail>,
        source: &'static str,
        complete_inventory: bool,
    ) -> Self {
        let coverage = if drives.is_empty() {
            "unavailable"
        } else if complete_inventory
            && drives.iter().all(|drive| {
                drive.capacity_bytes.is_some()
                    && drive.health.is_some()
                    && drive.power_cycles.is_some()
                    && drive.power_on_hours.is_some()
                    && drive.temperature_c.is_some()
                    && drive.trim_supported.is_some()
                    && (drive.kind != "ssd" || drive.wear_percent.is_some())
            })
        {
            "complete"
        } else {
            "partial"
        };
        Self {
            drives,
            source,
            coverage,
        }
    }

    fn unavailable(source: &'static str) -> Self {
        Self {
            drives: Vec::new(),
            source,
            coverage: "unavailable",
        }
    }
}

/// Read storage telemetry without elevating or changing drive settings.
pub(super) fn probe_storage() -> StorageSnapshot {
    native::probe(Instant::now() + STORAGE_DEADLINE)
}
