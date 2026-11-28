use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{DriveDetail, StorageSnapshot};

pub(super) const SOURCE: &str = "linux.sysfs";
const MAX_DRIVES: usize = 32;
const MAX_SMART_BYTES: u64 = 65_536;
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
    let mut queried_smart = false;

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

            if let Some(program) = smartctl
                && Instant::now() + SMART_TIMEOUT < deadline
                && device_is_active(&path)
                && let Some(data) = smart_data(program, &drive.id)
            {
                queried_smart = true;
                apply_smart(&mut drive, &data);
            }
            Some(drive)
        })
        .collect();
    let source = if queried_smart {
        "linux.sysfs+smartctl"
    } else {
        SOURCE
    };
    StorageSnapshot::from_drives(drives, source, complete)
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
    drive.health = data["smart_status"]["passed"].as_bool().map(|passed| {
        if passed {
            "SMART passed"
        } else {
            "SMART warning"
        }
        .into()
    });
    drive.wear_percent = nvme["percentage_used"].as_u64();
    drive.power_on_hours = nvme["power_on_hours"]
        .as_u64()
        .or_else(|| data["power_on_time"]["hours"].as_u64());
    drive.power_cycles = nvme["power_cycles"]
        .as_u64()
        .or_else(|| data["power_cycle_count"].as_u64());
    drive.temperature_c = nvme["temperature"]
        .as_i64()
        .or_else(|| data["temperature"]["current"].as_i64());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
