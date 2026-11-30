use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crate::dashboard::{read_probe, start_probe};
use crate::platform;
use crate::watch::linux_pressure_avg10;

use super::{LinuxFilesystem, LinuxHealth, LinuxMemory, LinuxZram};

static THERMAL: AtomicBool = AtomicBool::new(false);

/// Take one snapshot without running a background collector.
pub fn sample_linux_health() -> LinuxHealth {
    let deadline = Instant::now() + Duration::from_millis(750);
    let thermal = start_probe(&THERMAL, platform::current_temperature);
    let meminfo = kernel_text("/proc/meminfo", 64 * 1024);
    let memory = meminfo
        .as_deref()
        .and_then(|text| usage(text, "MemTotal:", "MemAvailable:"));
    let swap = meminfo
        .as_deref()
        .and_then(|text| usage(text, "SwapTotal:", "SwapFree:"));
    let zram = kernel_text("/proc/swaps", 64 * 1024).and_then(|text| {
        zram_usage(&text, |name| {
            kernel_text(Path::new("/sys/block").join(name).join("mm_stat"), 1024)
        })
    });
    let cpu_pressure_percent = linux_pressure_avg10("/proc/pressure/cpu").ok();
    let memory_pressure_percent = linux_pressure_avg10("/proc/pressure/memory").ok();
    let io_pressure_percent = linux_pressure_avg10("/proc/pressure/io").ok();
    let power_profile = platform::linux_power_profile();
    let thermal = read_probe(thermal, deadline);
    LinuxHealth {
        cpu_pressure_percent,
        memory_pressure_percent,
        io_pressure_percent,
        memory,
        swap,
        zram,
        temperature_c: thermal.as_ref().and_then(|reading| reading.value_c),
        temperature_source: thermal
            .and_then(|reading| reading.value_c.map(|_| reading.source.into_owned())),
        power_profile,
        cpu_governor: platform::cpu_governor(),
    }
}

pub(in crate::dashboard) fn root_filesystem() -> Option<LinuxFilesystem> {
    parse_root_mount(&kernel_text("/proc/self/mountinfo", 1024 * 1024)?)
}

fn kernel_text(path: impl AsRef<Path>, limit: u64) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

fn usage(input: &str, total: &str, available: &str) -> Option<LinuxMemory> {
    let total_bytes = kib_field(input, total)?;
    let available_bytes = kib_field(input, available)?;
    (available_bytes <= total_bytes).then_some(LinuxMemory {
        total_bytes,
        available_bytes,
    })
}

fn kib_field(input: &str, key: &str) -> Option<u64> {
    let mut matches = input.lines().filter_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        (fields.next()? == key).then_some(fields)
    });
    let mut fields = matches.next()?;
    let value = fields.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
    (fields.next() == Some("kB") && fields.next().is_none() && matches.next().is_none())
        .then_some(value)
}

fn zram_usage(input: &str, stats: impl Fn(&str) -> Option<String>) -> Option<LinuxZram> {
    let mut lines = input.lines();
    if !lines
        .next()?
        .split_ascii_whitespace()
        .eq(["Filename", "Type", "Size", "Used", "Priority"])
    {
        return None;
    }
    let mut devices = BTreeSet::new();
    for line in lines {
        let Some(name) = line
            .split_ascii_whitespace()
            .next()
            .and_then(|path| path.strip_prefix("/dev/zram"))
        else {
            continue;
        };
        if name.is_empty() || name.len() > 10 || !name.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        devices.insert(name);
        if devices.len() > 32 {
            return None;
        }
    }
    let totals = devices
        .iter()
        .try_fold((0u64, 0u64), |(original, resident), index| {
            let text = stats(&format!("zram{index}"))?;
            let mut fields = text.split_ascii_whitespace();
            let uncompressed = fields.next()?.parse::<u64>().ok()?;
            let used = fields.nth(1)?.parse::<u64>().ok()?;
            Some((
                original.checked_add(uncompressed)?,
                resident.checked_add(used)?,
            ))
        });
    Some(LinuxZram {
        swap_devices: u32::try_from(devices.len()).ok()?,
        original_bytes: totals.map(|(original, _)| original),
        resident_bytes: totals.map(|(_, resident)| resident),
    })
}

fn parse_root_mount(input: &str) -> Option<LinuxFilesystem> {
    let mut roots = input.lines().filter_map(|line| {
        let (mount, details) = line.split_once(" - ")?;
        let mut fields = mount.split_ascii_whitespace();
        (fields.nth(4)? == "/").then_some((fields.next()?, details))
    });
    let (mount_options, details) = roots.next()?;
    if roots.next().is_some() {
        return None;
    }
    let mut details = details.split_ascii_whitespace();
    let name = details.next()?;
    let super_options = details.nth(1)?;
    if name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return None;
    }
    let modes = mount_options.split(',').chain(super_options.split(','));
    let mut discard = None;
    for option in modes {
        discard = match option {
            "discard=async" => Some("async"),
            "discard=sync" => Some("sync"),
            "discard" if discard.is_none() => Some("configured"),
            _ => discard,
        };
    }
    Some(LinuxFilesystem {
        name: name.into(),
        discard,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_kib_and_preserves_zero_swap_and_missing_memory() {
        let input = "MemTotal: 8000 kB\nMemAvailable: 1425 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n";
        assert_eq!(
            usage(input, "MemTotal:", "MemAvailable:")
                .unwrap()
                .available_bytes,
            1_459_200
        );
        assert_eq!(
            usage(input, "SwapTotal:", "SwapFree:").unwrap().total_bytes,
            0
        );
        assert!(
            usage(
                "MemTotal: 8000 kB\nMemFree: 42 kB",
                "MemTotal:",
                "MemAvailable:"
            )
            .is_none()
        );
        assert!(usage("SwapTotal: 0 kB\nSwapFree: 1 kB", "SwapTotal:", "SwapFree:").is_none());
    }

    #[test]
    fn zram_totals_cover_only_active_swap_devices_and_require_all_stats() {
        let swaps = "Filename Type Size Used Priority\n/dev/zram0 partition 64 32 100\n/swapfile file 256 1 -2\n/dev/zram2 partition 96 50 90\n";
        let usage = zram_usage(swaps, |name| match name {
            "zram0" => Some("1000 300 512 0".into()),
            "zram2" => Some("2000 500 1024 0".into()),
            _ => panic!("unlisted device requested"),
        })
        .unwrap();
        assert_eq!(usage.swap_devices, 2);
        assert_eq!(usage.original_bytes, Some(3000));
        assert_eq!(usage.resident_bytes, Some(1536));
        assert_eq!(zram_usage(swaps, |_| None).unwrap().resident_bytes, None);
    }

    #[test]
    fn reads_only_the_root_filesystem_and_detects_reported_discard() {
        let root = "29 18 0:24 /@ / rw,relatime - btrfs /dev/root rw,discard=async\n";
        let other = "30 29 0:25 / /data rw,discard - ext4 /dev/data rw\n";
        let mount = parse_root_mount(&format!("{other}{root}")).unwrap();
        assert_eq!(mount.name, "btrfs");
        assert_eq!(mount.discard, Some("async"));
        assert!(parse_root_mount(other).is_none());
        assert!(parse_root_mount(&format!("{root}{root}")).is_none());
        assert_eq!(
            parse_root_mount(&root.replace(",discard=async", ""))
                .unwrap()
                .discard,
            None
        );
    }

    #[test]
    fn reads_memory_and_root_mount_from_the_running_linux_kernel() {
        let health = sample_linux_health();
        assert!(health.memory.is_some_and(
            |reading| reading.total_bytes > 0 && reading.available_bytes <= reading.total_bytes
        ));
        assert!(
            health
                .cpu_pressure_percent
                .is_none_or(|percent| (0.0..=100.0).contains(&percent))
        );
        assert!(root_filesystem().is_some());
    }
}
