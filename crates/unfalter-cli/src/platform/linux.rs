use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use unfalter_core::baseline::{PowerState, TemperatureReading};
use unfalter_core::{BatteryReading, BatteryUnit, Probe, ProbeError, Quality, VolumeReading};

use crate::dashboard::BatteryDetail;

pub(super) const VOLUME_SOURCE: &str = "linux.statvfs";
pub(super) const BATTERY_SOURCE: &str = "linux.power_supply";
pub(super) const OS_FAMILY: &str = "linux";

const POWER_SUPPLY: &str = "/sys/class/power_supply";
const MAX_SUPPLIES: usize = 128;
const MAX_ATTRIBUTE_BYTES: u64 = 64;

pub(super) fn volume() -> Probe<VolumeReading> {
    let stats = rustix::fs::statvfs("/").map_err(|error| {
        probe_error(
            io::Error::from_raw_os_error(error.raw_os_error()),
            "could not read root filesystem capacity",
        )
    })?;
    let invalid = || ProbeError::new(Quality::Invalid, "invalid root filesystem capacity");
    Ok(VolumeReading {
        available_bytes: stats
            .f_bavail
            .checked_mul(stats.f_frsize)
            .ok_or_else(invalid)?,
        capacity_bytes: stats
            .f_blocks
            .checked_mul(stats.f_frsize)
            .ok_or_else(invalid)?,
    })
}

pub(super) fn batteries() -> Vec<Probe<BatteryReading>> {
    report_batteries(read_battery)
}

pub(super) fn battery_details() -> Vec<Probe<BatteryDetail>> {
    report_batteries(read_battery_detail)
}

pub(super) fn battery_power() -> Vec<Probe<Option<f64>>> {
    report_batteries(read_battery_power)
}

fn read_battery_power(device: &Path) -> io::Result<Option<Option<f64>>> {
    if !is_present_battery(device)?
        || read_attribute(device, "scope")?.is_some_and(|value| value.trim() == "Device")
    {
        return Ok(None);
    }
    let value = |name| {
        read_attribute(device, name)
            .ok()
            .flatten()?
            .trim()
            .parse::<i64>()
            .ok()
    };
    let watts = value("power_now")
        .map(|power| power.unsigned_abs() as f64 / 1e6)
        .or_else(|| {
            let current = value("current_now")?.unsigned_abs() as f64;
            let voltage = value("voltage_now").filter(|voltage| *voltage > 0)? as f64;
            Some(current * voltage / 1e12)
        });
    let status = read_attribute(device, "status")?;
    Ok(Some(watts.and_then(|watts| {
        signed_watts(status.as_deref()?.trim(), watts)
    })))
}

fn signed_watts(status: &str, watts: f64) -> Option<f64> {
    match status {
        "Charging" if watts > 0.0 => Some(watts),
        "Discharging" if watts > 0.0 => Some(-watts),
        "Full" | "Not charging" if watts == 0.0 => Some(0.0),
        _ => None,
    }
}

fn report_batteries<T>(read: impl Fn(&Path) -> io::Result<Option<T>>) -> Vec<Probe<T>> {
    match enumerate_batteries(Path::new(POWER_SUPPLY), read) {
        Ok(readings) if readings.is_empty() => {
            vec![Err(ProbeError::new(Quality::Absent, "no battery detected"))]
        }
        Ok(readings) => readings,
        Err(error) => vec![Err(error)],
    }
}

fn enumerate_batteries<T>(
    root: &Path,
    read: impl Fn(&Path) -> io::Result<Option<T>>,
) -> Probe<Vec<Probe<T>>> {
    let enumeration_error = |error| probe_error(error, "could not enumerate power supplies");
    let mut entries = fs::read_dir(root)
        .map_err(enumeration_error)?
        .take(MAX_SUPPLIES + 1)
        .collect::<io::Result<Vec<_>>>()
        .map_err(enumeration_error)?;
    if entries.len() > MAX_SUPPLIES {
        return Err(ProbeError::new(
            Quality::Unavailable,
            "too many power supplies",
        ));
    }
    entries.sort_unstable_by_key(|entry| entry.file_name());

    Ok(entries
        .iter()
        .filter_map(|entry| match read(&entry.path()) {
            Ok(None) => None,
            Ok(Some(reading)) => Some(Ok(reading)),
            Err(error) => Some(Err(probe_error(error, "could not read battery capacity"))),
        })
        .collect())
}

fn read_battery(device: &Path) -> io::Result<Option<BatteryReading>> {
    if !is_present_battery(device)? {
        return Ok(None);
    }
    read_battery_capacity(device).map(Some)
}

fn is_present_battery(device: &Path) -> io::Result<bool> {
    let kind = read_attribute(device, "type")?.ok_or(ErrorKind::NotFound)?;
    if kind.trim() != "Battery" {
        return Ok(false);
    }
    match read_attribute(device, "present")?.as_deref().map(str::trim) {
        Some("0") => Ok(false),
        Some("1") | None => Ok(true),
        Some(_) => Err(ErrorKind::InvalidData.into()),
    }
}

fn read_battery_capacity(device: &Path) -> io::Result<BatteryReading> {
    for (full_name, design_name, unit) in [
        (
            "energy_full",
            "energy_full_design",
            BatteryUnit::MicrowattHours,
        ),
        (
            "charge_full",
            "charge_full_design",
            BatteryUnit::MicroampHours,
        ),
    ] {
        let full = read_attribute(device, full_name)?.map(|value| parse_capacity(&value));
        let design = read_attribute(device, design_name)?.map(|value| parse_capacity(&value));
        if let (Some(full_charge), Some(design)) = (full.transpose()?, design.transpose()?) {
            return Ok(BatteryReading {
                full_charge,
                design,
                unit,
            });
        }
    }
    Err(ErrorKind::NotFound.into())
}

fn read_battery_detail(device: &Path) -> io::Result<Option<BatteryDetail>> {
    let optional_attribute = |name| read_attribute(device, name).ok().flatten();
    if !is_present_battery(device)?
        || optional_attribute("scope").is_some_and(|value| value.trim() == "Device")
    {
        return Ok(None);
    }

    let capacity = read_battery_capacity(device).ok();
    let charge_percent = optional_attribute("capacity")
        .and_then(|value| value.trim().parse().ok())
        .or_else(|| {
            let reading = capacity
                .as_ref()
                .filter(|reading| reading.full_charge != 0)?;
            let now = match reading.unit {
                BatteryUnit::MicrowattHours => "energy_now",
                BatteryUnit::MicroampHours => "charge_now",
                _ => return None,
            };
            let remaining = parse_capacity(&optional_attribute(now)?).ok()?;
            Some((remaining as f64 / reading.full_charge as f64 * 100.0).min(100.0))
        });
    let cycles = optional_attribute("cycle_count").and_then(|value| parse_capacity(&value).ok());
    let status = optional_attribute("status");
    let state = status
        .as_deref()
        .map(str::trim)
        .filter(|value| *value != "Unknown");
    Ok(Some(BatteryDetail::from_readings(
        capacity,
        charge_percent,
        cycles,
        state,
    )))
}

fn parse_capacity(value: &str) -> io::Result<u64> {
    value
        .trim()
        .parse()
        .map_err(|_| ErrorKind::InvalidData.into())
}

fn read_attribute(device: &Path, name: &str) -> io::Result<Option<String>> {
    let file = match File::open(device.join(name)) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut value = String::new();
    file.take(MAX_ATTRIBUTE_BYTES + 1)
        .read_to_string(&mut value)?;
    if value.len() as u64 > MAX_ATTRIBUTE_BYTES || value.trim().is_empty() {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(Some(value))
}

fn probe_error(error: io::Error, reason: &'static str) -> ProbeError {
    let quality = match error.kind() {
        ErrorKind::PermissionDenied => Quality::Denied,
        ErrorKind::InvalidData => Quality::Invalid,
        ErrorKind::Unsupported => Quality::Unsupported,
        _ => Quality::Unavailable,
    };
    ProbeError::new(quality, reason)
}

#[derive(Clone, Debug)]
pub(super) struct CpuSample {
    sys_idle: u64,
    sys_busy: u64,
    proc_busy: u64,
}

static OS_CANCELLED: AtomicBool = AtomicBool::new(false);

pub(super) struct Guard {
    prev_int: Option<libc::sigaction>,
    prev_term: Option<libc::sigaction>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev_int {
            // SAFETY: Restores the previous SIGINT action saved during construction.
            unsafe {
                libc::sigaction(libc::SIGINT, &prev, std::ptr::null_mut());
            }
        }
        if let Some(prev) = self.prev_term {
            // SAFETY: Restores the previous SIGTERM action saved during construction.
            unsafe {
                libc::sigaction(libc::SIGTERM, &prev, std::ptr::null_mut());
            }
        }
    }
}

extern "C" fn signal_handler(_sig: libc::c_int) {
    OS_CANCELLED.store(true, Ordering::SeqCst);
}

pub(super) fn install_cancel_guard(_flag: Arc<AtomicBool>) -> Guard {
    OS_CANCELLED.store(false, Ordering::SeqCst);
    // SAFETY: `sigaction` with an async-signal-safe handler writing only an AtomicBool.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = signal_handler as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = libc::SA_RESTART;

        let mut prev_int: libc::sigaction = std::mem::zeroed();
        let prev_int = if libc::sigaction(libc::SIGINT, &action, &mut prev_int) == 0 {
            Some(prev_int)
        } else {
            None
        };
        let mut prev_term: libc::sigaction = std::mem::zeroed();
        let prev_term = if libc::sigaction(libc::SIGTERM, &action, &mut prev_term) == 0 {
            Some(prev_term)
        } else {
            None
        };
        Guard {
            prev_int,
            prev_term,
        }
    }
}

pub(super) fn os_cancel_requested() -> bool {
    OS_CANCELLED.load(Ordering::Relaxed)
}

pub(super) fn os_version() -> String {
    let pretty = fs::read_to_string("/etc/os-release").ok().and_then(|text| {
        text.lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
            .map(|val| val.trim_matches('"').trim().to_string())
    });
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|s| s.trim().to_string());
    match (pretty, kernel) {
        (Some(p), Some(k)) if !p.is_empty() && !k.is_empty() => format!("{p} (kernel {k})"),
        (Some(p), _) if !p.is_empty() => p,
        (_, Some(k)) if !k.is_empty() => format!("Linux {k}"),
        _ => "Linux".into(),
    }
}

pub(super) fn power_and_profile() -> (PowerState, String) {
    let power = read_linux_power();
    let profile = linux_power_profile();
    (power, profile)
}

fn read_linux_power() -> PowerState {
    let Ok(entries) = fs::read_dir(POWER_SUPPLY) else {
        return PowerState::Unknown;
    };
    let mut discharging = false;
    let mut charging_or_full = false;
    let mut mains_offline = false;
    for entry in entries.take(MAX_SUPPLIES).flatten() {
        let device = entry.path();
        if read_attribute(&device, "scope")
            .ok()
            .flatten()
            .is_some_and(|s| s.trim() == "Device")
        {
            continue;
        }
        let kind = read_attribute(&device, "type")
            .ok()
            .flatten()
            .unwrap_or_default();
        match kind.trim() {
            "Mains" => match read_attribute(&device, "online")
                .ok()
                .flatten()
                .as_deref()
                .map(str::trim)
            {
                Some("1") => return PowerState::Ac,
                Some("0") => mains_offline = true,
                _ => {}
            },
            "Battery" => match read_attribute(&device, "status")
                .ok()
                .flatten()
                .as_deref()
                .map(str::trim)
            {
                Some("Discharging") => discharging = true,
                Some("Charging" | "Full") => charging_or_full = true,
                _ => {}
            },
            _ => {}
        }
    }
    if discharging || mains_offline {
        PowerState::Battery
    } else if charging_or_full {
        PowerState::Ac
    } else {
        PowerState::Unknown
    }
}

pub(super) fn linux_power_profile() -> String {
    if let Ok(Some(profile)) = read_attribute(Path::new("/sys/firmware/acpi"), "platform_profile") {
        let trimmed = profile.trim();
        return match trimmed {
            "low-power" => "power_saver".into(),
            "balanced" => "balanced".into(),
            "performance" => "performance".into(),
            other if !other.is_empty() => other.to_ascii_lowercase(),
            _ => "unknown".into(),
        };
    }
    if let Ok(Some(gov)) = read_attribute(
        Path::new("/sys/devices/system/cpu/cpufreq/policy0"),
        "scaling_governor",
    ) {
        let trimmed = gov.trim();
        if !trimmed.is_empty() {
            return trimmed.to_ascii_lowercase();
        }
    }
    "unknown".into()
}

pub(super) fn temperature() -> TemperatureReading {
    read_temperature(
        Path::new("/sys/class/hwmon"),
        Path::new("/sys/class/thermal"),
    )
}

fn read_temperature(hwmon: &Path, thermal_zones: &Path) -> TemperatureReading {
    let mut saw_denied = false;
    let mut fallback = None;
    for (root, label, input, source) in [
        (hwmon, "name", "temp1_input", "linux.hwmon"),
        (thermal_zones, "type", "temp", "linux.thermal_zone"),
    ] {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut sorted: Vec<_> = entries.take(MAX_SUPPLIES).flatten().collect();
        sorted.sort_unstable_by_key(|entry| entry.file_name());
        for entry in sorted {
            let dir = entry.path();
            let name = match read_attribute(&dir, label) {
                Ok(Some(name)) => name.trim().to_ascii_lowercase(),
                Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                    saw_denied = true;
                    continue;
                }
                _ => continue,
            };
            let cpu = if root == hwmon {
                matches!(name.as_str(), "coretemp" | "k10temp" | "zenpower")
            } else {
                name.contains("x86_pkg_temp") || name.contains("cpu")
            };
            let generic = name == "acpitz" || (root == hwmon && name == "thinkpad");
            if !cpu && (!generic || fallback.is_some()) {
                continue;
            }
            match read_attribute(&dir, input) {
                Ok(Some(raw)) => {
                    if let Ok(millideg) = raw.trim().parse::<i64>() {
                        let reading = TemperatureReading::valid(millideg as f64 / 1000.0, source);
                        if cpu {
                            return reading;
                        }
                        fallback = Some(reading);
                    }
                }
                Err(error) if error.kind() == ErrorKind::PermissionDenied => saw_denied = true,
                _ => {}
            }
        }
    }
    if let Some(reading) = fallback {
        return reading;
    }
    if saw_denied {
        TemperatureReading::missing(
            Quality::Denied,
            "linux.thermal",
            "thermal_sensor_permission_denied",
        )
    } else {
        TemperatureReading::missing(Quality::Absent, "linux.thermal", "no_cpu_thermal_sensor")
    }
}

pub(super) fn sample_cpu_times() -> Option<CpuSample> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    let cpu_line = stat.lines().find(|line| line.starts_with("cpu "))?;
    let fields: Vec<u64> = cpu_line
        .split_ascii_whitespace()
        .skip(1)
        .filter_map(|part| part.parse::<u64>().ok())
        .collect();
    if fields.len() < 4 {
        return None;
    }
    let idle = fields[3].saturating_add(fields.get(4).copied().unwrap_or(0));
    let busy = fields[0]
        .saturating_add(fields[1])
        .saturating_add(fields[2])
        .saturating_add(fields.get(5).copied().unwrap_or(0))
        .saturating_add(fields.get(6).copied().unwrap_or(0))
        .saturating_add(fields.get(7).copied().unwrap_or(0));

    let self_stat = fs::read_to_string("/proc/self/stat").ok()?;
    let after_comm = self_stat.rsplit_once(')')?.1;
    let rest: Vec<&str> = after_comm.split_ascii_whitespace().collect();
    // Fields after ')': state(0), ppid(1), ..., utime(11), stime(12).
    let utime: u64 = rest.get(11)?.parse().ok()?;
    let stime: u64 = rest.get(12)?.parse().ok()?;
    Some(CpuSample {
        sys_idle: idle,
        sys_busy: busy,
        proc_busy: utime.saturating_add(stime),
    })
}

pub(super) fn external_cpu_busy(before: &CpuSample, after: &CpuSample) -> Option<f64> {
    let sys_idle_d = after.sys_idle.saturating_sub(before.sys_idle);
    let sys_busy_d = after.sys_busy.saturating_sub(before.sys_busy);
    let sys_total = sys_idle_d.saturating_add(sys_busy_d);
    if sys_total == 0 {
        return None;
    }
    let proc_busy = after.proc_busy.saturating_sub(before.proc_busy);
    let external = sys_busy_d.saturating_sub(proc_busy);
    Some((external as f64 / sys_total as f64).clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_temperature_takes_precedence_over_generic_acpi() {
        let directory = tempfile::tempdir().unwrap();
        let hwmon = directory.path().join("hwmon");
        let thermal = directory.path().join("thermal");
        for (root, device, label, name, input, value) in [
            (&hwmon, "hwmon0", "name", "acpitz", "temp1_input", "30000"),
            (&hwmon, "hwmon1", "name", "coretemp", "temp1_input", "55000"),
            (
                &thermal,
                "thermal_zone0",
                "type",
                "x86_pkg_temp",
                "temp",
                "54000",
            ),
        ] {
            let path = root.join(device);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join(label), name).unwrap();
            fs::write(path.join(input), value).unwrap();
        }
        assert_eq!(read_temperature(&hwmon, &thermal).value_c, Some(55.0));

        fs::remove_file(hwmon.join("hwmon1/temp1_input")).unwrap();
        let reading = read_temperature(&hwmon, &thermal);
        assert_eq!(reading.value_c, Some(54.0));
        assert_eq!(reading.source, "linux.thermal_zone");

        fs::remove_file(thermal.join("thermal_zone0/temp")).unwrap();
        assert_eq!(read_temperature(&hwmon, &thermal).value_c, Some(30.0));
    }

    #[test]
    fn battery_power_uses_sysfs_units_and_requires_known_direction() {
        let directory = tempfile::tempdir().unwrap();
        let device = directory.path();
        for (name, value) in [
            ("type", "Battery\n"),
            ("status", "Discharging\n"),
            ("current_now", "-1500000\n"),
            ("voltage_now", "12000000\n"),
        ] {
            fs::write(device.join(name), value).unwrap();
        }
        assert_eq!(read_battery_power(device).unwrap(), Some(Some(-18.0)));

        fs::write(device.join("power_now"), "24000000\n").unwrap();
        fs::write(device.join("status"), "Charging\n").unwrap();
        assert_eq!(read_battery_power(device).unwrap(), Some(Some(24.0)));

        fs::write(device.join("status"), "Unknown\n").unwrap();
        assert_eq!(read_battery_power(device).unwrap(), Some(None));
    }

    #[test]
    fn parses_sysfs_capacity_and_rejects_negative_or_overflowing_values() {
        assert_eq!(parse_capacity("1200000\n").unwrap(), 1_200_000);
        for invalid in ["-1\n", "18446744073709551616\n", "12 mAh\n"] {
            assert_eq!(
                parse_capacity(invalid).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn dashboard_battery_uses_matching_energy_units_and_skips_peripherals() {
        let directory = tempfile::tempdir().unwrap();
        for (name, value) in [
            ("type", "Battery\n"),
            ("energy_now", "20\n"),
            ("energy_full", "40\n"),
            ("energy_full_design", "50\n"),
            ("cycle_count", "0\n"),
            ("status", "Discharging\n"),
        ] {
            fs::write(directory.path().join(name), value).unwrap();
        }
        let reading = read_battery_detail(directory.path()).unwrap().unwrap();
        assert_eq!(reading.charge_percent, Some(50.0));
        assert_eq!(reading.health_percent, Some(80.0));
        assert_eq!(reading.cycle_count, Some(0));
        assert_eq!(reading.state.as_deref(), Some("Discharging"));

        fs::write(directory.path().join("scope"), "Device\n").unwrap();
        assert!(read_battery_detail(directory.path()).unwrap().is_none());
    }
}
