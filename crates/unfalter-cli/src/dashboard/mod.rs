pub mod battery;
pub mod cleanup;
pub mod linux_health;
mod maintenance;
pub mod processes;
#[cfg(windows)]
pub mod quick_view;
pub mod slowdown;
pub mod startup;
mod storage;

use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
pub use unfalter_core::Observation;

use crate::{MachineCheck, report};
pub use battery::{BatteryDetail, BatterySnapshot};
pub use maintenance::{StorageMaintenance, open_drive_utility};
pub use storage::{DriveDetail, LinuxDriveDetails, StorageSnapshot};

static STORAGE_ACTIVE: AtomicBool = AtomicBool::new(false);
static BATTERY_ACTIVE: AtomicBool = AtomicBool::new(false);
static MAINTENANCE_ACTIVE: AtomicBool = AtomicBool::new(false);
const DEADLINE: Duration = Duration::from_secs(5);

/// One dashboard reading with independent hardware coverage.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct DashboardSnapshot {
    pub check: MachineCheck,
    pub storage: StorageSnapshot,
    pub battery: BatterySnapshot,
    pub memory: Observation,
    pub maintenance: StorageMaintenance,
}

impl DashboardSnapshot {
    /// Collect diagnostics on demand without persisting history or changing device state.
    pub fn run() -> io::Result<Self> {
        let deadline = Instant::now() + DEADLINE;
        let storage = start_probe(&STORAGE_ACTIVE, storage::probe_storage);
        let battery = start_probe(&BATTERY_ACTIVE, battery::probe_battery);
        let maintenance = start_probe(&MAINTENANCE_ACTIVE, maintenance::read);
        let check = MachineCheck::run()?;
        let memory = sample_memory()?;

        Ok(Self {
            check,
            storage: read_probe(storage, deadline).unwrap_or(StorageSnapshot {
                drives: Vec::new(),
                source: "probe_deadline",
                coverage: "unavailable",
            }),
            battery: read_probe(battery, deadline).unwrap_or(BatterySnapshot {
                batteries: Vec::new(),
                power_source: "unknown",
                source: "probe_deadline",
                coverage: "unavailable",
            }),
            memory,
            maintenance: read_probe(maintenance, deadline).unwrap_or_default(),
        })
    }

    /// Export the displayed snapshot without replacing an existing file.
    pub fn save_html(&self, path: &Path) -> io::Result<()> {
        report::save_report(path, |out| self.write_html(out))
    }

    fn write_html(&self, out: &mut impl Write) -> io::Result<()> {
        report::html_start(
            out,
            &self.check.data,
            self.check.sampled_at_utc(),
            self.check.status.as_str(),
            "Unfalter system report",
        )?;
        writeln!(
            out,
            "<h2>Storage</h2><p>{} · {}</p>",
            report::escape_html(self.storage.coverage),
            report::escape_html(self.storage.source)
        )?;
        for drive in &self.storage.drives {
            writeln!(
                out,
                "<article><h3>{}</h3><dl>",
                report::escape_html(&drive.name)
            )?;
            line(out, "Media", drive.kind)?;
            line(out, "Capacity", metric(drive.capacity_bytes, " bytes"))?;
            line(
                out,
                "Reported health",
                drive.health.as_deref().unwrap_or("Unavailable"),
            )?;
            line(out, "Wear used", metric(drive.wear_percent, "%"))?;
            line(out, "Power-on hours", metric(drive.power_on_hours, " h"))?;
            line(out, "Power cycles", metric(drive.power_cycles, ""))?;
            line(out, "Temperature", metric(drive.temperature_c, " °C"))?;
            line(
                out,
                "TRIM / discard",
                drive.trim_supported.map_or("Unavailable", |supported| {
                    if supported {
                        "Supported"
                    } else {
                        "Unsupported"
                    }
                }),
            )?;
            if let Some(details) = &drive.linux {
                optional_line(out, "SMART source", details.smart_source, "")?;
                optional_line(
                    out,
                    "SMART updated (Unix time)",
                    details.smart_updated_seconds,
                    "",
                )?;
                optional_line(out, "Temperature source", details.temperature_source, "")?;
                optional_line(out, "Available spare", details.spare_percent, "%")?;
                optional_line(out, "Media/data integrity errors", details.media_errors, "")?;
                optional_line(out, "Unsafe shutdowns", details.unsafe_shutdowns, "")?;
            }
            writeln!(out, "</dl></article>")?;
        }
        if let Some(schedule) = &self.maintenance.trim_schedule {
            writeln!(
                out,
                "<p>Periodic TRIM · {}</p>",
                report::escape_html(schedule)
            )?;
        }
        if let Some(filesystem) = &self.maintenance.root_filesystem {
            writeln!(
                out,
                "<p>Root filesystem · {}<br>Mount discard · {}</p>",
                report::escape_html(&filesystem.name),
                report::escape_html(filesystem.discard.unwrap_or("No option reported")),
            )?;
        }
        writeln!(
            out,
            "<h2>Battery</h2><p>{} · {}</p>",
            report::escape_html(self.battery.coverage),
            report::escape_html(self.battery.source)
        )?;
        writeln!(
            out,
            "<p>Power source · {}</p>",
            report::escape_html(self.battery.power_source)
        )?;
        for (index, battery) in self.battery.batteries.iter().enumerate() {
            writeln!(out, "<article><h3>Battery {}</h3><dl>", index + 1)?;
            line(out, "Charge", percentage(battery.charge_percent))?;
            line(out, "Health", percentage(battery.health_percent))?;
            line(out, "Charge cycles", metric(battery.cycle_count, ""))?;
            line(
                out,
                "Status",
                battery.state.as_deref().unwrap_or("Unavailable"),
            )?;
            let unit = battery
                .capacity_unit
                .map_or(String::new(), |unit| format!(" {unit}"));
            line(
                out,
                "Full-charge capacity",
                metric(battery.full_charge, &unit),
            )?;
            line(
                out,
                "Design capacity",
                metric(battery.design_capacity, &unit),
            )?;
            if let Some(details) = &battery.linux {
                optional_line(out, "Remaining energy", details.remaining_energy_wh, " Wh")?;
                optional_line(
                    out,
                    "Remaining charge",
                    details.remaining_charge_mah,
                    " mAh",
                )?;
                optional_line(out, "Voltage", details.voltage_v, " V")?;
                optional_line(
                    out,
                    "Minimum design voltage",
                    details.design_voltage_v,
                    " V",
                )?;
                optional_line(out, "Temperature", details.temperature_c, " °C")?;
                optional_line(out, "Chemistry", details.technology.as_deref(), "")?;
                optional_line(
                    out,
                    "Charge start threshold",
                    details.charge_start_percent,
                    "%",
                )?;
                optional_line(out, "Charge end threshold", details.charge_end_percent, "%")?;
                optional_line(
                    out,
                    "Estimated time to empty",
                    details.time_to_empty_seconds,
                    " s",
                )?;
                optional_line(
                    out,
                    "Estimated time to full",
                    details.time_to_full_seconds,
                    " s",
                )?;
            }
            writeln!(out, "</dl></article>")?;
        }
        writeln!(out, "<h2>Memory</h2><dl>")?;
        line(
            out,
            &self.memory.metric_id,
            metric(self.memory.value, &format!(" {}", self.memory.unit)),
        )?;
        writeln!(out, "</dl></main></body></html>")
    }
}

fn metric(value: Option<impl std::fmt::Display>, unit: &str) -> String {
    value.map_or_else(|| "Unavailable".into(), |value| format!("{value}{unit}"))
}

fn optional_line(
    out: &mut impl Write,
    label: &str,
    value: Option<impl std::fmt::Display>,
    unit: &str,
) -> io::Result<()> {
    if let Some(value) = value {
        line(out, label, format!("{value}{unit}"))?;
    }
    Ok(())
}

fn percentage(value: Option<f64>) -> String {
    value.map_or_else(|| "Unavailable".into(), |value| format!("{value:.1}%"))
}

fn line(out: &mut impl Write, label: &str, value: impl AsRef<str>) -> io::Result<()> {
    writeln!(
        out,
        "<dt>{}</dt><dd>{}</dd>",
        report::escape_html(label),
        report::escape_html(value.as_ref())
    )
}

struct ActiveProbe(&'static AtomicBool);

impl Drop for ActiveProbe {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn start_probe<T: Send + 'static>(
    active: &'static AtomicBool,
    probe: fn() -> T,
) -> Option<Receiver<T>> {
    // A stalled driver may outlive a refresh. Avoid starting another copy of the same probe.
    active
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .ok()?;
    let guard = ActiveProbe(active);
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let result = probe();
            drop(guard);
            let _ = sender.send(result);
        })
        .ok()?;
    Some(receiver)
}

fn read_probe<T>(receiver: Option<Receiver<T>>, deadline: Instant) -> Option<T> {
    receiver?
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
}

/// Read a fresh, platform-native memory observation for the foreground chart.
pub fn sample_memory() -> io::Result<Observation> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let sampled_at = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .map_err(io::Error::other)?;
        Ok(crate::watch::memory_observation(
            "memory".into(),
            sampled_at,
        ))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use unfalter_core::{ProbeError, Quality};

    #[test]
    fn report_preserves_the_sample_and_escapes_device_values() -> io::Result<()> {
        let timestamp = "2026-11-29T01:00:00Z";
        let snapshot = DashboardSnapshot {
            check: MachineCheck::from_observations(Vec::new(), timestamp.into()),
            storage: StorageSnapshot {
                drives: vec![DriveDetail {
                    id: "disk-1".into(),
                    name: "SSD <script>".into(),
                    kind: "ssd",
                    capacity_bytes: Some(1024),
                    health: None,
                    wear_percent: None,
                    power_on_hours: None,
                    power_cycles: Some(9),
                    temperature_c: None,
                    trim_supported: Some(true),
                    linux: Some(LinuxDriveDetails {
                        smart_source: Some("UDisks SMART cache"),
                        spare_percent: Some(100),
                        ..Default::default()
                    }),
                }],
                source: "fixture",
                coverage: "partial",
            },
            battery: BatterySnapshot {
                batteries: vec![BatteryDetail {
                    id: "battery-1".into(),
                    charge_percent: Some(50.0),
                    health_percent: Some(80.0),
                    cycle_count: None,
                    state: None,
                    full_charge: None,
                    design_capacity: None,
                    capacity_unit: None,
                    linux: Some(battery::LinuxBatteryDetails {
                        voltage_v: Some(17.2),
                        time_to_empty_seconds: Some(3600),
                        ..Default::default()
                    }),
                }],
                source: "fixture",
                coverage: "partial",
                power_source: "ac",
            },
            memory: Observation::volume(
                Err(ProbeError::new(Quality::Unavailable, "fixture")),
                "fixture",
                timestamp.into(),
            ),
            maintenance: StorageMaintenance::default(),
        };
        let mut buffer = Vec::new();
        snapshot.write_html(&mut buffer)?;
        let html = String::from_utf8(buffer).map_err(io::Error::other)?;
        assert!(html.contains(timestamp));
        assert!(html.contains("SSD &lt;script&gt;"));
        assert!(html.contains("<dt>Charge</dt><dd>50.0%</dd>"));
        assert!(html.contains("<dt>Health</dt><dd>80.0%</dd>"));
        assert!(html.contains("<dt>Power cycles</dt><dd>9</dd>"));
        Ok(())
    }
}
