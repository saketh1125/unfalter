use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::slice;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

use super::QuickActivity;
use crate::{
    platform::{windows_power_status, windows_volume},
    watch::physical_memory,
};

const GPU_BUFFER_LIMIT: u32 = 1024 * 1024;

/// Keeps one native counter query open for the lifetime of a visible panel.
pub struct ActivitySampler(Option<Counters>);

impl Default for ActivitySampler {
    fn default() -> Self {
        Self(Counters::open())
    }
}

impl ActivitySampler {
    /// Read passive system counters. CPU and GPU describe the interval since the preceding read.
    pub fn sample(&self) -> QuickActivity {
        let (cpu_percent, gpu_percent) = self
            .0
            .as_ref()
            .and_then(Counters::percentages)
            .unwrap_or_default();
        let memory = physical_memory().ok();
        let power = windows_power_status();
        let battery_present = power.and_then(|status| match status.BatteryFlag {
            128 => Some(false),
            255 => None,
            _ => Some(true),
        });
        // SAFETY: The system uptime call has no pointer arguments.
        let uptime = unsafe { GetTickCount64() };
        QuickActivity {
            cpu_percent,
            gpu_percent,
            memory_available_bytes: memory.map(|(_, available)| available),
            memory_total_bytes: memory.map(|(total, _)| total),
            volume_free_bytes: windows_volume().ok().and_then(|volume| {
                (volume.capacity_bytes > 0 && volume.available_bytes <= volume.capacity_bytes)
                    .then_some(volume.available_bytes)
            }),
            battery_percent: power
                .map(|status| status.BatteryLifePercent)
                .filter(|&value| value <= 100 && battery_present != Some(false)),
            battery_present,
            power_source: power.and_then(|status| match status.ACLineStatus {
                1 => Some("ac"),
                0 => Some("battery"),
                _ => None,
            }),
            uptime_seconds: uptime / 1000,
        }
    }
}

struct Counters {
    query: Query,
    cpu: Option<PDH_HCOUNTER>,
    gpu: Option<PDH_HCOUNTER>,
}

impl Counters {
    fn open() -> Option<Self> {
        let mut handle = null_mut();
        // SAFETY: A null data source selects real-time data and handle is writable.
        if unsafe { PdhOpenQueryW(null(), 0, &mut handle) } != ERROR_SUCCESS {
            return None;
        }
        let query = Query(handle);
        let cpu = query.add(r"\Processor Information(_Total)\% Processor Time");
        let gpu = query.add(r"\GPU Engine(*)\Utilization Percentage");
        if cpu.is_none() && gpu.is_none() {
            return None;
        }
        query.collect()?;
        Some(Self { query, cpu, gpu })
    }

    fn percentages(&self) -> Option<(Option<f64>, Option<f64>)> {
        self.query.collect()?;
        Some((self.cpu.and_then(cpu_load), self.gpu.and_then(gpu_load)))
    }
}

struct Query(PDH_HQUERY);

impl Query {
    fn add(&self, path: &str) -> Option<PDH_HCOUNTER> {
        let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut counter = null_mut();
        // SAFETY: This query owns the returned counter and the path is NUL-terminated.
        let result = unsafe { PdhAddEnglishCounterW(self.0, path.as_ptr(), 0, &mut counter) };
        (result == ERROR_SUCCESS).then_some(counter)
    }

    fn collect(&self) -> Option<()> {
        // SAFETY: The query is owned and used on the same thread for the entire sample.
        (unsafe { PdhCollectQueryData(self.0) } == ERROR_SUCCESS).then_some(())
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: Closing the owned query also closes its counters.
        unsafe { PdhCloseQuery(self.0) };
    }
}

fn counter_percent(value: PDH_FMT_COUNTERVALUE) -> Option<f64> {
    if !matches!(value.CStatus, PDH_CSTATUS_NEW_DATA | PDH_CSTATUS_VALID_DATA) {
        return None;
    }
    // SAFETY: Both reads request PDH_FMT_DOUBLE.
    let percent = unsafe { value.Anonymous.doubleValue };
    (0.0..=100.0).contains(&percent).then_some(percent)
}

fn cpu_load(counter: PDH_HCOUNTER) -> Option<f64> {
    let mut value = PDH_FMT_COUNTERVALUE::default();
    // SAFETY: The query still owns counter and value is writable in the requested format.
    let result =
        unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, null_mut(), &mut value) };
    (result == ERROR_SUCCESS).then(|| counter_percent(value))?
}

fn gpu_load(counter: PDH_HCOUNTER) -> Option<f64> {
    let mut bytes = 0;
    let mut count = 0;
    // SAFETY: The null buffer queries its required size. Both output integers are writable.
    let result = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, null_mut())
    };
    if result != PDH_MORE_DATA || bytes == 0 || bytes > GPU_BUFFER_LIMIT {
        return None;
    }
    let item_size = size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
    let mut buffer = vec![0_u64; (bytes as usize).div_ceil(size_of::<u64>())];
    let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
    let capacity = bytes;
    // SAFETY: This allocation is writable, aligned and at least capacity bytes long.
    let result = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, items)
    };
    if result != ERROR_SUCCESS || bytes > capacity || count as usize > bytes as usize / item_size {
        return None;
    }
    // SAFETY: PDH wrote count complete items into the initialized, aligned buffer.
    let items = unsafe { slice::from_raw_parts(items, count as usize) };
    busiest_engine(items.iter().filter_map(|item| {
        let percent = counter_percent(item.FmtValue)?;
        let base = buffer.as_ptr().cast::<u16>();
        let offset = item.szName.addr().checked_sub(base.addr())?;
        let remaining = (bytes as usize).checked_sub(offset)?;
        if offset < count as usize * item_size || !offset.is_multiple_of(2) || remaining < 2 {
            return None;
        }
        // SAFETY: The name is inside the returned buffer past the fixed-size item array.
        let text = unsafe { slice::from_raw_parts(base.add(offset / 2), remaining / 2) };
        let length = text.iter().position(|&character| character == 0)?;
        Some((String::from_utf16(&text[..length]).ok()?, percent))
    }))
}

fn busiest_engine(instances: impl IntoIterator<Item = (String, f64)>) -> Option<f64> {
    let mut engines = HashMap::<String, f64>::new();
    for (instance, percent) in instances {
        let Some((pid, engine)) = instance
            .strip_prefix("pid_")
            .and_then(|name| name.split_once('_'))
        else {
            continue;
        };
        let Some((engine, _)) = engine.split_once("_engtype_") else {
            continue;
        };
        if pid.parse::<u32>().is_ok() && engine.starts_with("luid_") && engine.contains("_eng_") {
            *engines.entry(engine.into()).or_default() += percent;
        }
    }
    engines
        .into_values()
        .reduce(f64::max)
        .map(|value| value.min(100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_load_adds_processes_on_the_same_engine_and_keeps_adapters_distinct() {
        let instances = [
            ("pid_4_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 34.0),
            ("pid_5_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 38.0),
            ("pid_5_luid_0x0_0x2_phys_0_eng_0_engtype_3D", 50.0),
            ("pid_5_luid_0x0_0x1_phys_0_eng_1_engtype_Copy", 40.0),
            ("_Total", 99.0),
        ];
        assert_eq!(
            busiest_engine(instances.map(|(name, load)| (name.into(), load))),
            Some(72.0)
        );
        assert_eq!(busiest_engine([("_Total".into(), 0.0)]), None);
    }

    #[test]
    fn native_quick_view_reports_physical_memory_and_system_counters() {
        let reading = ActivitySampler::default().sample();
        assert!(
            reading
                .memory_total_bytes
                .zip(reading.memory_available_bytes)
                .is_some_and(|(total, available)| total > 0 && available <= total)
        );
    }
}
