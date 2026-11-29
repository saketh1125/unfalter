use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use unfalter_core::baseline::PowerState;

use super::{SlowdownCapture, SlowdownProcess, SlowdownSample, capture_power, summarize};
use crate::platform::current_power_state;

const MAX_SAMPLES: usize = 30;
const INTERVAL: Duration = Duration::from_secs(1);
const HORIZON: Duration = Duration::from_millis(30_500);
const CANCEL_POLL: Duration = Duration::from_millis(40);
const PROCESS_BUDGET: Duration = Duration::from_millis(150);
const DISK_BUDGET: Duration = Duration::from_millis(50);
const MAX_PROCESSES: usize = 4096;
const MAX_BLOCK_DEVICES: usize = 256;
const TOP_PROCESSES: usize = 5;
const SMALL_READ: u64 = 4096;

pub(super) fn record(cancel: &AtomicBool) -> io::Result<SlowdownCapture> {
    record_for(cancel, MAX_SAMPLES, INTERVAL, HORIZON)
}

fn record_for(
    cancel: &AtomicBool,
    max_samples: usize,
    interval: Duration,
    horizon: Duration,
) -> io::Result<SlowdownCapture> {
    check_cancel(cancel)?;
    let recorded_at_utc = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    let start = Instant::now();
    let deadline = start + horizon;
    let mut previous = Snapshot::read(deadline, cancel);
    let mut next = previous.at + interval;
    let mut samples = Vec::with_capacity(max_samples);
    let mut power = Vec::with_capacity(max_samples + 1);
    power.push(previous.power);

    while samples.len() < max_samples && next <= deadline {
        wait_until(next, cancel)?;
        if Instant::now() >= deadline {
            break;
        }
        let current = Snapshot::read(deadline, cancel);
        check_cancel(cancel)?;
        if Instant::now() > deadline {
            break;
        }

        power.push(current.power);
        if current.at.duration_since(previous.at) <= interval * 2 {
            samples.push(current.sample(&previous, start));
        }
        next += interval;
        let now = Instant::now();
        if next <= now {
            next = now + interval;
        }
        previous = current;
    }

    check_cancel(cancel)?;
    if !samples.iter().any(|sample| {
        sample.cpu_percent.is_some()
            || sample.available_memory_bytes.is_some()
            || sample.swap_pages_in_per_sec.is_some()
            || sample.memory_pressure_percent.is_some()
            || sample.io_pressure_percent.is_some()
            || sample.disk_read_latency_ms.is_some()
            || sample.disk_write_latency_ms.is_some()
            || sample.top_processes.is_some()
    }) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "no telemetry intervals were collected before the recording deadline",
        ));
    }

    Ok(SlowdownCapture {
        recorded_at_utc,
        elapsed_ms: milliseconds(start.elapsed()),
        sample_count: samples.len() as u32,
        power_source: capture_power(power),
        summary: summarize(&samples),
        samples,
    })
}

struct Snapshot {
    at: Instant,
    cpu: Option<CpuTimes>,
    available: Option<u64>,
    swap_pages_in: Option<TimedCounter>,
    memory_pressure: Option<TimedCounter>,
    io_pressure: Option<TimedCounter>,
    disks: Option<DiskSnapshot>,
    processes: Option<HashMap<u32, ProcessTime>>,
    power: PowerState,
}

impl Snapshot {
    fn read(deadline: Instant, cancel: &AtomicBool) -> Self {
        let cpu = read_cpu_times();
        Self {
            at: Instant::now(),
            cpu,
            available: read_text("/proc/meminfo", 65_536).and_then(|text| mem_available(&text)),
            swap_pages_in: TimedCounter::read("/proc/vmstat", 65_536, swap_pages_in),
            memory_pressure: TimedCounter::read("/proc/pressure/memory", SMALL_READ, psi_total),
            io_pressure: TimedCounter::read("/proc/pressure/io", SMALL_READ, psi_total),
            disks: read_disk_times(Path::new("/sys/block"), deadline, cancel),
            processes: read_process_times(deadline, cancel),
            power: current_power_state(),
        }
    }

    fn sample(&self, before: &Self, start: Instant) -> SlowdownSample {
        let interval = self.at.duration_since(before.at);
        let cpu_delta = before
            .cpu
            .zip(self.cpu)
            .and_then(|(old, new)| new.delta(old));
        let (read, write) = before
            .disks
            .as_ref()
            .zip(self.disks.as_ref())
            .map_or((None, None), |(old, new)| disk_latency(old, new));
        let processes = before.processes.as_ref().zip(self.processes.as_ref());

        SlowdownSample {
            elapsed_ms: milliseconds(self.at.duration_since(start)),
            interval_ms: milliseconds(interval),
            cpu_percent: cpu_delta.map(|(busy, total)| busy as f64 / total as f64 * 100.0),
            available_memory_bytes: self.available.map(|bytes| bytes as f64),
            committed_memory_bytes: None,
            commit_limit_bytes: None,
            pages_input_per_sec: None,
            swap_pages_in_per_sec: counter_rate(before.swap_pages_in, self.swap_pages_in),
            memory_pressure_percent: pressure_percent(before.memory_pressure, self.memory_pressure),
            io_pressure_percent: pressure_percent(before.io_pressure, self.io_pressure),
            disk_read_latency_ms: read,
            disk_write_latency_ms: write,
            top_processes: processes
                .zip(cpu_delta)
                .and_then(|((old, new), (_, total))| {
                    rank_processes(old, new, total as f64 / interval.as_secs_f64())
                }),
        }
    }
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "recording canceled",
        ));
    }
    Ok(())
}

fn wait_until(target: Instant, cancel: &AtomicBool) -> io::Result<()> {
    loop {
        check_cancel(cancel)?;
        let remaining = target.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        thread::sleep(remaining.min(CANCEL_POLL));
    }
}

fn milliseconds(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

fn read_text(path: impl AsRef<Path>, max_bytes: u64) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= max_bytes).then(|| {
        String::from_utf8(bytes)
            .unwrap_or_else(|invalid| String::from_utf8_lossy(invalid.as_bytes()).into_owned())
    })
}

#[derive(Clone, Copy)]
struct CpuTimes([u64; 8]);

impl CpuTimes {
    fn delta(self, before: Self) -> Option<(u64, u64)> {
        let mut ticks = [0; 8];
        for ((delta, after), before) in ticks.iter_mut().zip(self.0).zip(before.0) {
            *delta = after.checked_sub(before)?;
        }
        // These eight counters already include guest time in user and nice.
        let [user, nice, system, idle, iowait, irq, softirq, steal] = ticks;
        let busy = [user, nice, system, irq, softirq]
            .into_iter()
            .try_fold(0u64, u64::checked_add)?;
        let total = [idle, iowait, steal]
            .into_iter()
            .try_fold(busy, u64::checked_add)?;
        (total > 0).then_some((busy, total))
    }
}

fn read_cpu_times() -> Option<CpuTimes> {
    let file = File::open("/proc/stat").ok()?.take(SMALL_READ + 1);
    let mut first = String::new();
    BufReader::new(file).read_line(&mut first).ok()?;
    if first.len() as u64 > SMALL_READ {
        return None;
    }
    parse_cpu_times(&first)
}

fn parse_cpu_times(line: &str) -> Option<CpuTimes> {
    let mut fields = line.split_ascii_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let mut ticks = [0; 8];
    for value in &mut ticks {
        *value = fields.next()?.parse().ok()?;
    }
    Some(CpuTimes(ticks))
}

fn named_field<'a>(text: &'a str, name: &str) -> Option<impl Iterator<Item = &'a str>> {
    text.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        (fields.next()? == name).then_some(fields)
    })
}

fn mem_available(text: &str) -> Option<u64> {
    let mut fields = named_field(text, "MemAvailable:")?;
    let size = fields.next()?.parse::<u64>().ok()?;
    if fields.next()? != "kB" {
        return None;
    }
    size.checked_mul(1024)
}

fn swap_pages_in(text: &str) -> Option<u64> {
    named_field(text, "pswpin")?.next()?.parse().ok()
}

fn psi_total(text: &str) -> Option<u64> {
    let mut totals = named_field(text, "some")?.filter_map(|field| field.strip_prefix("total="));
    let total = totals.next()?.parse::<u64>().ok()?;
    totals.next().is_none().then_some(total)
}

#[derive(Clone, Copy)]
struct TimedCounter {
    value: u64,
    at: Instant,
}

impl TimedCounter {
    fn read(path: &str, limit: u64, parse: impl FnOnce(&str) -> Option<u64>) -> Option<Self> {
        let text = read_text(path, limit)?;
        let at = Instant::now();
        Some(Self {
            value: parse(&text)?,
            at,
        })
    }
}

fn counter_rate(before: Option<TimedCounter>, after: Option<TimedCounter>) -> Option<f64> {
    let (before, after) = before.zip(after)?;
    let elapsed = after.at.checked_duration_since(before.at)?;
    let delta = after.value.checked_sub(before.value)?;
    (!elapsed.is_zero()).then(|| delta as f64 / elapsed.as_secs_f64())
}

fn pressure_percent(before: Option<TimedCounter>, after: Option<TimedCounter>) -> Option<f64> {
    let percent = counter_rate(before, after)? / 10_000.0;
    (percent <= 100.0).then_some(percent)
}

#[derive(Clone, Copy)]
struct DiskTimes {
    read_count: u64,
    read_ms: u64,
    write_count: u64,
    write_ms: u64,
}

type DiskSnapshot = HashMap<u64, DiskTimes>;

fn read_disk_times(root: &Path, deadline: Instant, cancel: &AtomicBool) -> Option<DiskSnapshot> {
    let deadline = deadline.min(Instant::now() + DISK_BUDGET);
    let mut disks = HashMap::new();
    for (index, entry) in fs::read_dir(root).ok()?.enumerate() {
        if index >= MAX_BLOCK_DEVICES || Instant::now() >= deadline || check_cancel(cancel).is_err()
        {
            return None;
        }
        let path = entry.ok()?.path();
        // /sys/block contains whole disks. Skip virtual and stacked devices to count each I/O once.
        let target = fs::read_link(&path).ok()?;
        if target
            .strip_prefix("../devices")
            .ok()?
            .starts_with("virtual")
            || fs::read_dir(path.join("slaves")).ok()?.next().is_some()
        {
            continue;
        }
        let sequence = || {
            read_text(path.join("diskseq"), SMALL_READ)?
                .trim()
                .parse::<u64>()
                .ok()
        };
        let id = sequence()?;
        let stats = parse_disk_times(&read_text(path.join("stat"), SMALL_READ)?)?;
        if sequence()? != id || disks.insert(id, stats).is_some() {
            return None;
        }
    }
    (!disks.is_empty()).then_some(disks)
}

fn parse_disk_times(text: &str) -> Option<DiskTimes> {
    let mut fields = text.split_ascii_whitespace();
    Some(DiskTimes {
        read_count: fields.next()?.parse().ok()?,
        read_ms: fields.nth(2)?.parse().ok()?,
        write_count: fields.next()?.parse().ok()?,
        write_ms: fields.nth(2)?.parse().ok()?,
    })
}

fn disk_latency(old: &DiskSnapshot, new: &DiskSnapshot) -> (Option<f64>, Option<f64>) {
    if old.len() != new.len() {
        return (None, None);
    }
    let direction = |values: fn(&DiskTimes) -> (u64, u64)| {
        let (count, ms) = new
            .iter()
            .try_fold((0u64, 0u64), |(count, ms), (id, new)| {
                let (old_count, old_ms) = values(old.get(id)?);
                let (new_count, new_ms) = values(new);
                Some((
                    count.checked_add(new_count.checked_sub(old_count)?)?,
                    ms.checked_add(new_ms.checked_sub(old_ms)?)?,
                ))
            })?;
        (count > 0).then(|| ms as f64 / count as f64)
    };
    (
        direction(|time| (time.read_count, time.read_ms)),
        direction(|time| (time.write_count, time.write_ms)),
    )
}

struct ProcessTime {
    started: u64,
    ticks: u64,
    at: Instant,
    name: String,
}

fn read_process_times(deadline: Instant, cancel: &AtomicBool) -> Option<HashMap<u32, ProcessTime>> {
    let deadline = deadline.min(Instant::now() + PROCESS_BUDGET);
    let mut processes = HashMap::new();
    let mut pids = 0;
    for entry in fs::read_dir("/proc").ok()? {
        if Instant::now() >= deadline || check_cancel(cancel).is_err() {
            return None;
        }
        let entry = entry.ok()?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        pids += 1;
        if pids > MAX_PROCESSES {
            return None;
        }
        if let Some(stat) = read_text(entry.path().join("stat"), SMALL_READ)
            .and_then(|text| parse_process_stat(&text, pid, Instant::now()))
        {
            processes.insert(pid, stat);
        }
    }
    (!processes.is_empty()).then_some(processes)
}

fn parse_process_stat(text: &str, pid: u32, at: Instant) -> Option<ProcessTime> {
    let (id, named) = text.split_once(" (")?;
    if id.parse::<u32>().ok()? != pid {
        return None;
    }
    let (name, rest) = named.rsplit_once(") ")?;
    let mut fields = rest.split_ascii_whitespace();
    // Field positions are relative to the state immediately after the closing parenthesis.
    let user = fields.nth(11)?.parse::<u64>().ok()?;
    let system = fields.next()?.parse().ok()?;
    let started = fields.nth(6)?.parse().ok()?;
    Some(ProcessTime {
        started,
        ticks: user.checked_add(system)?,
        at,
        name: name.into(),
    })
}

fn process_cpu_percent(
    before: &ProcessTime,
    after: &ProcessTime,
    machine_ticks_per_sec: f64,
) -> Option<f64> {
    let capacity =
        after.at.checked_duration_since(before.at)?.as_secs_f64() * machine_ticks_per_sec;
    if before.started != after.started || !capacity.is_finite() || capacity <= 0.0 {
        return None;
    }
    Some((after.ticks.checked_sub(before.ticks)? as f64 / capacity * 100.0).min(100.0))
}

fn rank_processes(
    previous: &HashMap<u32, ProcessTime>,
    current: &HashMap<u32, ProcessTime>,
    machine_ticks_per_sec: f64,
) -> Option<Vec<SlowdownProcess>> {
    let mut compared = false;
    let mut candidates = Vec::new();
    for (&pid, after) in current {
        if let Some(percent) = previous
            .get(&pid)
            .and_then(|before| process_cpu_percent(before, after, machine_ticks_per_sec))
        {
            compared = true;
            if percent > 0.0 {
                candidates.push((pid, &after.name, percent));
            }
        }
    }
    if !compared {
        return None;
    }
    candidates.sort_unstable_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    Some(
        candidates
            .into_iter()
            .take(TOP_PROCESSES)
            .map(|(pid, name, cpu_percent)| SlowdownProcess {
                pid,
                name: (!name.is_empty()).then(|| name.clone()),
                cpu_percent,
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn cpu_delta_excludes_guest_double_counting_and_stall_time_from_busy() {
        let before = parse_cpu_times("cpu  10 2 10 10 2 0 0 0 2 0").unwrap();
        let after = parse_cpu_times("cpu  20 3 20 40 7 1 2 3 6 1").unwrap();
        assert_eq!(after.delta(before), Some((24, 62)));
        assert_eq!(before.delta(after), None);
        assert!(parse_cpu_times("cpu  20 3 invalid 40 7 1 2 3 6 1").is_none());
    }

    #[test]
    fn memory_uses_available_kibibytes() {
        assert_eq!(
            mem_available("MemFree: 20 kB\nMemAvailable: 4096 kB"),
            Some(4_194_304)
        );
        assert_eq!(mem_available("MemFree: 20 kB\nMemAvailable: 4096"), None);
        assert_eq!(mem_available("MemFree: 20 kB"), None);
    }

    #[test]
    fn swap_rate_uses_counter_delta_and_actual_interval() {
        let at = Instant::now();
        let old = Some(TimedCounter {
            value: swap_pages_in("pgpgin 999\npswpin 100\npswpout 5100").unwrap(),
            at,
        });
        let new = Some(TimedCounter {
            value: swap_pages_in("pgpgin 6000\npswpin 112\npswpout 9100").unwrap(),
            at: at + Duration::from_millis(1500),
        });
        assert_eq!(counter_rate(old, new), Some(8.0));
        assert_eq!(counter_rate(new, old), None);
        assert_eq!(counter_rate(old, None), None);
        assert_eq!(swap_pages_in("pgpgin 6000\npswpout 9100"), None);
    }

    #[test]
    fn pressure_uses_some_total_microseconds_and_rejects_reset() {
        let at = Instant::now();
        let old = Some(TimedCounter {
            value: psi_total("some avg10=99.99 total=200000\nfull total=10000").unwrap(),
            at,
        });
        let after = at + Duration::from_secs(2);
        let new = Some(TimedCounter {
            value: psi_total("some avg10=0.00 total=700000\nfull total=15000").unwrap(),
            at: after,
        });
        assert_eq!(pressure_percent(old, new), Some(25.0));
        assert_eq!(
            pressure_percent(
                old,
                Some(TimedCounter {
                    value: 800,
                    at: after
                })
            ),
            None
        );
        assert_eq!(psi_total("some avg10=4.0\nfull total=500"), None);
    }

    #[test]
    fn disk_snapshot_keeps_whole_leaf_devices() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let block = fixture.path().join("block");
        fs::create_dir(&block)?;
        let add_device = |name: &str, parent: &str, id: &str| -> io::Result<_> {
            let target = format!("../devices/{parent}/{name}");
            let resolved = block.join(&target);
            fs::create_dir_all(resolved.join("slaves"))?;
            fs::write(resolved.join("diskseq"), id)?;
            fs::write(resolved.join("stat"), "20 1 2 60 30 3 4 150 0 0 0")?;
            symlink(target, block.join(name))?;
            Ok(resolved)
        };
        let physical = add_device("sda", "pci/block", "1")?;
        fs::create_dir(physical.join("sda1"))?;
        add_device("loop0", "virtual/block", "2")?;
        let stacked = add_device("stack", "pci/block", "3")?;
        symlink(&physical, stacked.join("slaves/sda"))?;

        let disks = read_disk_times(
            &block,
            Instant::now() + Duration::from_secs(2),
            &AtomicBool::new(false),
        )
        .expect("the whole leaf disk has readable stats");
        assert_eq!(disks.len(), 1);
        let disk = disks.get(&1).expect("the physical whole disk is included");
        assert_eq!(
            (
                disk.read_count,
                disk.read_ms,
                disk.write_count,
                disk.write_ms
            ),
            (20, 60, 30, 150)
        );
        Ok(())
    }

    #[test]
    fn disk_latency_weights_completed_operations_and_requires_stable_disks() {
        let stats = |reads, ms| DiskTimes {
            read_count: reads,
            read_ms: ms,
            write_count: 5,
            write_ms: 30,
        };
        let before = DiskSnapshot::from([(1, stats(20, 100)), (2, stats(50, 150))]);
        let after = DiskSnapshot::from([(1, stats(22, 120)), (2, stats(58, 170))]);
        assert_eq!(disk_latency(&before, &after), (Some(4.0), None));
        let changed = DiskSnapshot::from([(1, stats(22, 120)), (3, stats(58, 170))]);
        assert_eq!(disk_latency(&before, &changed), (None, None));
        assert_eq!(disk_latency(&after, &before), (None, None));
    }

    #[test]
    fn process_cpu_uses_machine_capacity_and_rejects_reused_pids() {
        let at = Instant::now();
        let prefix = "41 (app (portable) 2) S 12 1 2 3 4 5 6 7 8 9";
        let before =
            parse_process_stat(&format!("{prefix} 20 10 12 13 14 15 16 17 987 0 0"), 41, at)
                .unwrap();
        let mut after = parse_process_stat(
            &format!("{prefix} 100 30 12 13 14 15 16 17 987 0 0"),
            41,
            at + Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(before.name, "app (portable) 2");
        assert_eq!(before.started, 987);
        assert_eq!(process_cpu_percent(&before, &after, 400.0), Some(12.5));
        after.started += 1;
        assert_eq!(process_cpu_percent(&before, &after, 400.0), None);
    }

    #[test]
    fn native_capture_collects_timed_cpu_and_memory_intervals() -> io::Result<()> {
        let capture = record_for(
            &AtomicBool::new(false),
            3,
            Duration::from_millis(250),
            Duration::from_secs(3),
        )?;
        assert_eq!(capture.sample_count, capture.samples.len() as u32);
        assert!(capture.sample_count > 0);
        assert!(capture.samples.iter().any(|sample| {
            sample
                .cpu_percent
                .is_some_and(|cpu| (0.0..=100.0).contains(&cpu))
        }));
        assert!(capture.samples.iter().all(|sample| {
            sample.interval_ms > 0
                && sample.elapsed_ms <= capture.elapsed_ms
                && sample
                    .available_memory_bytes
                    .is_some_and(|bytes| bytes > 0.0)
        }));
        assert!(
            capture
                .samples
                .windows(2)
                .all(|pair| pair[0].elapsed_ms < pair[1].elapsed_ms)
        );
        Ok(())
    }

    #[test]
    fn cancel_interrupts_a_waiting_capture() {
        let cancel = AtomicBool::new(false);
        let result = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(60));
                cancel.store(true, Ordering::Relaxed);
            });
            record(&cancel)
        });
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::Interrupted));
    }
}
