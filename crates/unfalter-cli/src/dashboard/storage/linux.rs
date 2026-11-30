use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use zbus::blocking::{Connection, Proxy};
use zbus::proxy::MethodFlags;
use zbus::zvariant::{Array, ObjectPath};

use crate::platform::linux_dbus::{self, Properties};

use super::{DriveDetail, LinuxDriveDetails, StorageSnapshot};

pub(super) const SOURCE: &str = "linux.sysfs";
const MAX_DRIVES: usize = 32;
const MAX_SMART_BYTES: u64 = 65_536;
const UDISKS: &str = "org.freedesktop.UDisks2";
const NVME_CONTROLLER: &str = "org.freedesktop.UDisks2.NVMe.Controller";
const SMART_TIMEOUT: Duration = Duration::from_millis(600);

pub(super) fn probe(deadline: Instant) -> StorageSnapshot {
    let Ok(devices) = fs::read_dir("/sys/block") else {
        return StorageSnapshot::unavailable(SOURCE);
    };
    let mut devices: Vec<_> = devices
        .filter_map(Result::ok)
        .filter(|device| device.path().join("device").is_dir())
        .take(MAX_DRIVES + 1)
        .collect();
    devices.sort_unstable_by_key(|device| device.file_name());
    let complete = devices.len() <= MAX_DRIVES;
    let smartctl = ["/usr/sbin/smartctl", "/usr/bin/smartctl"]
        .into_iter()
        .map(Path::new)
        .find(|program| program.is_file());
    let bus = linux_dbus::system_bus();

    let drives = devices
        .into_iter()
        .take(MAX_DRIVES)
        .filter_map(|entry| {
            let id = entry.file_name().into_string().ok()?;
            if !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            {
                return None;
            }
            let path = entry.path();
            let name = read(&path.join("device/model"))
                .or_else(|| read(&path.join("device/name")))
                .unwrap_or_else(|| id.clone());
            let mut drive = DriveDetail::new(id, name);
            drive.capacity_bytes =
                number(&path.join("size")).and_then(|sectors| sectors.checked_mul(512));
            drive.kind = match read(&path.join("queue/rotational")).as_deref() {
                Some("0") => "ssd",
                Some("1") => "hdd",
                _ => "unknown",
            };
            drive.trim_supported =
                number(&path.join("queue/discard_max_bytes")).map(|bytes| bytes > 0);

            let mut details = LinuxDriveDetails::default();
            if let Some(bus) = &bus
                && Instant::now() + SMART_TIMEOUT < deadline
            {
                read_udisks(bus, &mut drive, &mut details);
            }
            let active = device_is_active(&path);
            if (details.smart_source.is_none() || drive.power_cycles.is_none())
                && let Some(program) = smartctl
                && Instant::now() + SMART_TIMEOUT < deadline
                && active
                && let Some(data) = smart_data(program, &drive.id)
            {
                let had_cached_temperature = drive.temperature_c.is_some();
                apply_smart(&mut drive, &data);
                details.smart_source = Some(if details.smart_source.is_some() {
                    "UDisks SMART cache + smartctl"
                } else {
                    "smartctl"
                });
                if !had_cached_temperature && drive.temperature_c.is_some() {
                    details.temperature_source = Some("smartctl");
                }
            }
            if active && let Some(temperature) = hwmon_temperature(&path.join("device")) {
                drive.temperature_c = Some(temperature);
                details.temperature_source = Some("Linux hwmon");
            }
            drive.linux = Some(details);
            Some(drive)
        })
        .collect();
    StorageSnapshot::from_drives(drives, SOURCE, complete)
}

fn read_udisks(bus: &Connection, drive: &mut DriveDetail, details: &mut LinuxDriveDetails) {
    let object_id = drive.id.replace('-', "_2d");
    let block = format!("/org/freedesktop/UDisks2/block_devices/{object_id}");
    let Some(properties) =
        linux_dbus::properties(bus, UDISKS, &block, "org.freedesktop.UDisks2.Block")
    else {
        return;
    };
    let Some(path) = linux_dbus::value::<&ObjectPath<'_>>(&properties, "Drive")
        .map(ObjectPath::as_str)
        .filter(|path| path.starts_with("/org/freedesktop/UDisks2/drives/"))
    else {
        return;
    };

    if drive.id.starts_with("nvme") {
        let Some(properties) = linux_dbus::properties(bus, UDISKS, path, NVME_CONTROLLER) else {
            return;
        };
        let Some(updated) = positive_property(&properties, "SmartUpdated") else {
            return;
        };
        details.smart_source = Some("UDisks SMART cache");
        details.smart_updated_seconds = Some(updated);
        drive.health =
            linux_dbus::value::<&Array<'_>>(&properties, "SmartCriticalWarning").map(|warnings| {
                if warnings.is_empty() {
                    "SMART passed"
                } else {
                    "SMART warning"
                }
                .into()
            });
        drive.power_on_hours = positive_property(&properties, "SmartPowerOnHours");
        drive.temperature_c = linux_dbus::value::<u16>(&properties, "SmartTemperature")
            .and_then(|kelvin| celsius(f64::from(kelvin)));
        if let Some(attributes) = Proxy::new(bus, UDISKS, path, NVME_CONTROLLER)
            .and_then(|proxy| {
                proxy.call_with_flags::<_, _, Properties>(
                    "SmartGetAttributes",
                    MethodFlags::NoAutoStart.into(),
                    &(Properties::new(),),
                )
            })
            .ok()
            .flatten()
        {
            drive.wear_percent =
                linux_dbus::value::<u8>(&attributes, "percent_used").map(u64::from);
            drive.power_cycles = linux_dbus::value(&attributes, "power_cycles");
            details.spare_percent = linux_dbus::value(&attributes, "avail_spare");
            details.media_errors = linux_dbus::value(&attributes, "media_errors");
            details.unsafe_shutdowns = linux_dbus::value(&attributes, "unsafe_shutdowns");
        }
    } else {
        let Some(properties) =
            linux_dbus::properties(bus, UDISKS, path, "org.freedesktop.UDisks2.Drive.Ata")
        else {
            return;
        };
        let Some(updated) = positive_property(&properties, "SmartUpdated") else {
            return;
        };
        details.smart_source = Some("UDisks SMART cache");
        details.smart_updated_seconds = Some(updated);
        drive.health = linux_dbus::value::<bool>(&properties, "SmartFailing").map(|failing| {
            if failing {
                "SMART warning"
            } else {
                "SMART passed"
            }
            .into()
        });
        drive.power_on_hours =
            positive_property(&properties, "SmartPowerOnSeconds").map(|seconds| seconds / 3600);
        drive.temperature_c = linux_dbus::value(&properties, "SmartTemperature").and_then(celsius);
    }
    if drive.temperature_c.is_some() {
        details.temperature_source = Some("UDisks SMART cache");
    }
}

fn positive_property(properties: &Properties, name: &str) -> Option<u64> {
    linux_dbus::value(properties, name).filter(|value| *value > 0)
}

fn celsius(kelvin: f64) -> Option<i64> {
    (kelvin.is_finite() && kelvin > 0.0).then(|| (kelvin - 273.15).round() as i64)
}

fn hwmon_temperature(device: &Path) -> Option<i64> {
    for root in [device.to_path_buf(), device.join("hwmon")] {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for path in entries.flatten().take(64).map(|entry| entry.path()) {
            if !matches!(
                read(&path.join("name")).as_deref(),
                Some("nvme" | "drivetemp")
            ) {
                continue;
            }
            if let Some(millidegrees) =
                read(&path.join("temp1_input")).and_then(|value| value.parse::<i32>().ok())
            {
                return Some((f64::from(millidegrees) / 1_000.0).round() as i64);
            }
        }
    }
    None
}

fn read(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut raw = String::new();
    file.take(256).read_to_string(&mut raw).ok()?;
    let value = raw.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn number(path: &Path) -> Option<u64> {
    read(path)?.parse().ok()
}

fn device_is_active(path: &Path) -> bool {
    let state = read(&path.join("device/power/runtime_status"));
    match state.as_deref() {
        Some("active") => true,
        Some("unsupported") | None => {
            read(&path.join("device/device/power/runtime_status")).as_deref() == Some("active")
        }
        _ => false,
    }
}

fn smart_data(program: &Path, id: &str) -> Option<Value> {
    let mut command = Command::new(program);
    command.args(["-j", "-H", "-A"]);
    // ATA and SCSI can report standby without waking. For NVMe the caller checks runtime PM.
    if !id.starts_with("nvme") {
        command.args(["-n", "standby,0"]);
    }
    let mut child = command
        .arg(Path::new("/dev").join(id))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?.take(MAX_SMART_BYTES + 1);
    let reader = thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 <= MAX_SMART_BYTES).then_some(bytes)
    });
    let Ok(reader) = reader else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let deadline = Instant::now() + SMART_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                // If a driver keeps the process blocked, the outer deadline releases the UI
                // while its probe guard prevents repeated attempts from piling up.
                let _ = child.wait();
                return None;
            }
        }
    }
    let bytes = reader.join().ok()??;
    let data: Value = serde_json::from_slice(&bytes).ok()?;
    (data["smart_status"]["passed"].is_boolean()
        || data["nvme_smart_health_information_log"].is_object()
        || data["ata_smart_attributes"]["table"].is_array())
    .then_some(data)
}

fn apply_smart(drive: &mut DriveDetail, data: &Value) {
    let nvme = &data["nvme_smart_health_information_log"];
    drive.health = drive.health.take().or_else(|| {
        data["smart_status"]["passed"].as_bool().map(|passed| {
            if passed {
                "SMART passed"
            } else {
                "SMART warning"
            }
            .into()
        })
    });
    drive.wear_percent = drive
        .wear_percent
        .or_else(|| nvme["percentage_used"].as_u64());
    drive.power_on_hours = drive
        .power_on_hours
        .or_else(|| nvme["power_on_hours"].as_u64())
        .or_else(|| data["power_on_time"]["hours"].as_u64());
    drive.power_cycles = drive
        .power_cycles
        .or_else(|| nvme["power_cycles"].as_u64())
        .or_else(|| data["power_cycle_count"].as_u64());
    drive.temperature_c = drive
        .temperature_c
        .or_else(|| nvme["temperature"].as_i64())
        .or_else(|| data["temperature"]["current"].as_i64());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_an_associated_drive_hwmon_sensor() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let sensor = directory.path().join("hwmon0");
        fs::create_dir(&sensor)?;
        fs::write(sensor.join("name"), "nvme")?;
        fs::write(sensor.join("temp1_input"), "35850")?;
        assert_eq!(hwmon_temperature(directory.path()), Some(36));
        assert_eq!(celsius(308.0), Some(35));
        assert_eq!(celsius(0.0), None);
        Ok(())
    }

    #[test]
    fn smartctl_nvme_data_keeps_power_cycles_separate_from_hours_and_wear() {
        let mut drive = DriveDetail::new("fixture".into(), "Fixture".into());
        apply_smart(
            &mut drive,
            &json!({
                "smart_status": { "passed": true },
                "nvme_smart_health_information_log": {
                    "percentage_used": 8,
                    "power_cycles": 111,
                    "power_on_hours": 900,
                    "temperature": 42
                }
            }),
        );
        assert_eq!(drive.power_cycles, Some(111));
        assert_eq!(drive.power_on_hours, Some(900));
        assert_eq!(drive.wear_percent, Some(8));
        assert_eq!(drive.temperature_c, Some(42));
    }
}
