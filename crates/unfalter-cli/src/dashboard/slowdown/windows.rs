use std::collections::HashMap;
use std::io;
use std::mem::{size_of, size_of_val};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FILETIME, HANDLE};
use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE,
    PDH_HCOUNTER, PDH_HQUERY, PDH_RAW_COUNTER, PdhAddEnglishCounterW,
    PdhCalculateCounterFromRawValue, PdhCloseQuery, PdhCollectQueryData, PdhGetRawCounterValue,
    PdhOpenQueryW,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32EnumProcesses, K32GetPerformanceInfo, PERFORMANCE_INFORMATION,
};
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetActiveProcessorGroupCount, GetProcessTimes,
    GetSystemTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

use super::{SlowdownCapture, SlowdownProcess, SlowdownSample, capture_power, summarize};
use crate::platform::current_power_state;

const MAX_SAMPLES: usize = 30;
const INTERVAL: Duration = Duration::from_secs(1);
const MAX_INTERVAL: Duration = Duration::from_secs(2);
const HORIZON: Duration = Duration::from_millis(30_500);
const CANCEL_POLL: Duration = Duration::from_millis(40);
const MAX_PROCESSES: usize = 4096;
const PROCESS_BUDGET: Duration = Duration::from_millis(150);
const TOP_PROCESSES: usize = 5;

const COUNTER_PATHS: [&str; 4] = [
    r"\Processor Information(_Total)\% Processor Time",
    r"\Memory\Pages Input/sec",
    r"\PhysicalDisk(_Total)\Avg. Disk sec/Read",
    r"\PhysicalDisk(_Total)\Avg. Disk sec/Write",
];
type CounterReadings = [Option<PDH_RAW_COUNTER>; COUNTER_PATHS.len()];

pub(super) fn record(cancel: &AtomicBool) -> io::Result<SlowdownCapture> {
    check_cancel(cancel)?;
    let recorded_at_utc = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    let started = Instant::now();
    let deadline = started + HORIZON;
    let mut power = Vec::with_capacity(MAX_SAMPLES + 2);
    power.push(current_power_state());
    let query = CounterQuery::open();
    check_cancel(cancel)?;
    // SAFETY: These functions take no pointers and use the documented all-groups selector.
    let logical_cpus = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
    let one_processor_group = unsafe { GetActiveProcessorGroupCount() } == 1;
    let mut previous_at = Instant::now();
    let mut previous_counters = query.as_ref().map(CounterQuery::collect);
    check_cancel(cancel)?;
    let mut previous_cpu = one_processor_group.then(system_cpu_times).flatten();
    let mut previous_processes = process_times(cancel);
    let mut next = previous_at + INTERVAL;
    let mut samples = Vec::with_capacity(MAX_SAMPLES);

    while samples.len() < MAX_SAMPLES && next <= deadline {
        wait_until(next, cancel)?;
        let sampled_at = Instant::now();
        if sampled_at > deadline {
            break;
        }
        power.push(current_power_state());
        let counters = query.as_ref().map(CounterQuery::collect);
        check_cancel(cancel)?;
        if Instant::now() > deadline {
            break;
        }
        let system_cpu = one_processor_group.then(system_cpu_times).flatten();
        let processes = process_times(cancel);
        let interval = sampled_at.duration_since(previous_at);
        if interval > MAX_INTERVAL {
            previous_at = sampled_at;
            previous_cpu = system_cpu;
            previous_counters = counters;
            previous_processes = processes;
            next = sampled_at + INTERVAL;
            continue;
        }
        let [cpu, pages, read, write] = match (&query, previous_counters, counters) {
            (Some(query), Some(previous), Some(current)) => query.interval(previous, current),
            _ => [None; COUNTER_PATHS.len()],
        };
        let cpu_percent = cpu.filter(|value| *value <= 100.0).or_else(|| {
            let (before, after) = previous_cpu.zip(system_cpu)?;
            system_cpu_percent(before, after)
        });
        let [available, committed, limit] = read_memory();
        let top_processes = previous_processes
            .as_ref()
            .zip(processes.as_ref())
            .and_then(|(previous, current)| rank_processes(previous, current, logical_cpus));
        check_cancel(cancel)?;

        samples.push(SlowdownSample {
            elapsed_ms: milliseconds(sampled_at.duration_since(started)),
            interval_ms: milliseconds(interval),
            cpu_percent,
            available_memory_bytes: available,
            committed_memory_bytes: committed,
            commit_limit_bytes: limit,
            pages_input_per_sec: pages,
            swap_pages_in_per_sec: None,
            memory_pressure_percent: None,
            io_pressure_percent: None,
            disk_read_latency_ms: read.map(|seconds| seconds * 1000.0),
            disk_write_latency_ms: write.map(|seconds| seconds * 1000.0),
            top_processes,
        });
        previous_at = sampled_at;
        previous_counters = counters;
        previous_cpu = system_cpu;
        previous_processes = processes;
        next += INTERVAL;
        let now = Instant::now();
        if next <= now {
            next = now + INTERVAL;
        }
    }

    check_cancel(cancel)?;
    if !samples.iter().any(|sample| {
        sample.cpu_percent.is_some()
            || sample.available_memory_bytes.is_some()
            || sample.pages_input_per_sec.is_some()
            || sample.disk_read_latency_ms.is_some()
            || sample.disk_write_latency_ms.is_some()
            || sample.top_processes.is_some()
    }) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "no telemetry intervals were collected before the recording deadline",
        ));
    }
    power.push(current_power_state());
    Ok(SlowdownCapture {
        recorded_at_utc,
        elapsed_ms: milliseconds(started.elapsed()),
        sample_count: samples.len() as u32,
        power_source: capture_power(power),
        summary: summarize(&samples),
        samples,
    })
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

struct CounterQuery {
    query: PDH_HQUERY,
    counters: [PDH_HCOUNTER; COUNTER_PATHS.len()],
}

impl CounterQuery {
    fn open() -> Option<Self> {
        let mut query = null_mut();
        // SAFETY: A null data source selects local real-time data, and query is writable.
        if unsafe { PdhOpenQueryW(null(), 0, &mut query) } != ERROR_SUCCESS {
            return None;
        }
        let counters = COUNTER_PATHS.map(|path| {
            let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let mut counter = null_mut();
            // SAFETY: The query is open and the path is NUL-terminated UTF-16.
            if unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) }
                == ERROR_SUCCESS
            {
                counter
            } else {
                null_mut()
            }
        });
        let query = Self { query, counters };
        query
            .counters
            .iter()
            .any(|counter| !counter.is_null())
            .then_some(query)
    }

    fn collect(&self) -> CounterReadings {
        // SAFETY: The query is owned by self and used only by this capture thread.
        if unsafe { PdhCollectQueryData(self.query) } != ERROR_SUCCESS {
            return [None; COUNTER_PATHS.len()];
        }
        self.counters.map(|counter| {
            if counter.is_null() {
                return None;
            }
            let mut raw = PDH_RAW_COUNTER::default();
            // SAFETY: This query owns the counter, and raw is writable.
            let status = unsafe { PdhGetRawCounterValue(counter, null_mut(), &mut raw) };
            (status == ERROR_SUCCESS && data_valid(raw.CStatus)).then_some(raw)
        })
    }

    fn interval(&self, previous: CounterReadings, current: CounterReadings) -> [Option<f64>; 4] {
        // The PDH header defines these flags for unscaled, uncapped double values.
        const NO_SCALE: u32 = 0x0000_1000;
        const NO_CAP_100: u32 = 0x0000_8000;
        std::array::from_fn(|index| {
            let (previous, current) = previous[index].zip(current[index])?;
            // For the disk average timers SecondValue is the cumulative operation count.
            if index >= 2 && current.SecondValue <= previous.SecondValue {
                return None;
            }
            let mut value = PDH_FMT_COUNTERVALUE::default();
            // SAFETY: The counter remains owned by this query and the input/output values are valid.
            let status = unsafe {
                PdhCalculateCounterFromRawValue(
                    self.counters[index],
                    PDH_FMT_DOUBLE | NO_SCALE | NO_CAP_100,
                    &current,
                    &previous,
                    &mut value,
                )
            };
            if status != ERROR_SUCCESS || !data_valid(value.CStatus) {
                return None;
            }
            // SAFETY: PDH_FMT_DOUBLE selects the initialized double union member.
            let value = unsafe { value.Anonymous.doubleValue };
            (value.is_finite() && value >= 0.0).then_some(value)
        })
    }
}

impl Drop for CounterQuery {
    fn drop(&mut self) {
        // SAFETY: PdhCloseQuery closes this uniquely owned query and all its counters.
        unsafe { PdhCloseQuery(self.query) };
    }
}

fn data_valid(status: u32) -> bool {
    matches!(status, PDH_CSTATUS_NEW_DATA | PDH_CSTATUS_VALID_DATA)
}

fn system_cpu_times() -> Option<(u64, u64)> {
    let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
    // SAFETY: All three FILETIME outputs are writable.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some((
        filetime_ticks(idle),
        filetime_ticks(kernel).checked_add(filetime_ticks(user))?,
    ))
}

fn system_cpu_percent(before: (u64, u64), after: (u64, u64)) -> Option<f64> {
    let idle = after.0.checked_sub(before.0)?;
    let total = after.1.checked_sub(before.1)?;
    let busy = total.checked_sub(idle)?;
    (total > 0).then(|| busy as f64 / total as f64 * 100.0)
}

fn read_memory() -> [Option<f64>; 3] {
    let size = size_of::<PERFORMANCE_INFORMATION>() as u32;
    let mut info = PERFORMANCE_INFORMATION {
        cb: size,
        ..Default::default()
    };
    // SAFETY: info is writable for size bytes and has the corresponding size field.
    if unsafe { K32GetPerformanceInfo(&mut info, size) } == 0 || info.PageSize == 0 {
        return [None; 3];
    }
    [info.PhysicalAvailable, info.CommitTotal, info.CommitLimit]
        .map(|pages| Some(pages as f64 * info.PageSize as f64))
}

struct ProcessTime {
    created: u64,
    ticks: u64,
    sampled_at: Instant,
}

fn process_times(cancel: &AtomicBool) -> Option<HashMap<u32, ProcessTime>> {
    let deadline = Instant::now() + PROCESS_BUDGET;
    let mut ids = [0; MAX_PROCESSES];
    let size = size_of_val(&ids) as u32;
    let mut written = 0;
    // SAFETY: The array provides size writable bytes, and written is writable.
    let status = unsafe { K32EnumProcesses(ids.as_mut_ptr(), size, &mut written) };
    if status == 0 || written >= size {
        return None;
    }
    let mut processes = HashMap::new();
    for &id in ids.get(..written as usize / size_of::<u32>())? {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return None;
        }
        if let Some(time) =
            open_process(id).and_then(|handle| read_process_time(handle.as_raw_handle()))
        {
            processes.insert(id, time);
        }
    }
    (!processes.is_empty()).then_some(processes)
}

fn open_process(id: u32) -> Option<OwnedHandle> {
    // SAFETY: A PID and query-only access mask are valid inputs to OpenProcess.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: OpenProcess returned a new owned process handle.
    Some(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn read_process_time(handle: HANDLE) -> Option<ProcessTime> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: The caller owns a live process handle and all time values are writable.
    if unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some(ProcessTime {
        created: filetime_ticks(created),
        ticks: filetime_ticks(kernel).checked_add(filetime_ticks(user))?,
        sampled_at: Instant::now(),
    })
}

fn filetime_ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

fn process_cpu_percent(
    before: &ProcessTime,
    after: &ProcessTime,
    logical_cpus: u32,
) -> Option<f64> {
    let capacity = after
        .sampled_at
        .checked_duration_since(before.sampled_at)?
        .as_secs_f64()
        * f64::from(logical_cpus)
        * 10_000_000.0;
    if before.created != after.created || capacity == 0.0 {
        return None;
    }
    Some((after.ticks.checked_sub(before.ticks)? as f64 / capacity * 100.0).min(100.0))
}

fn rank_processes(
    previous: &HashMap<u32, ProcessTime>,
    current: &HashMap<u32, ProcessTime>,
    logical_cpus: u32,
) -> Option<Vec<SlowdownProcess>> {
    let mut compared = false;
    let mut candidates = Vec::new();
    for (&pid, after) in current {
        if let Some(cpu_percent) = previous
            .get(&pid)
            .and_then(|before| process_cpu_percent(before, after, logical_cpus))
        {
            compared = true;
            if cpu_percent > 0.0 {
                candidates.push((pid, after.created, cpu_percent));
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
            .map(|(pid, created, cpu_percent)| SlowdownProcess {
                pid,
                name: process_name(pid, created),
                cpu_percent,
            })
            .collect(),
    )
}

fn process_name(pid: u32, created: u64) -> Option<String> {
    let process = open_process(pid)?;
    let handle = process.as_raw_handle();
    if read_process_time(handle)?.created != created {
        return None;
    }
    let mut path = [0; 1024];
    let mut length = path.len() as u32;
    // SAFETY: The process handle remains live and the path and length are writable.
    if unsafe { QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut length) } == 0 {
        return None;
    }
    let path = path.get(..length as usize)?;
    let name = path.rsplit(|unit| *unit == u16::from(b'\\')).next()?;
    (!name.is_empty()).then(|| String::from_utf16_lossy(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_cpu_uses_machine_capacity_and_rejects_reused_pids() {
        let before = ProcessTime {
            created: 1,
            ticks: 200,
            sampled_at: Instant::now(),
        };
        let mut after = ProcessTime {
            created: 1,
            ticks: 10_000_200,
            sampled_at: before.sampled_at + Duration::from_secs(2),
        };
        assert_eq!(process_cpu_percent(&before, &after, 4), Some(12.5));
        after.created = 2;
        assert_eq!(process_cpu_percent(&before, &after, 4), None);
    }
}
