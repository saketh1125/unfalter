use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use unfalter_core::baseline::{
    BaselineKey, CacheMode, PowerState, SessionContext, TemperatureReading, WorkloadSpec,
};
use unfalter_core::{BatteryReading, Observation, Probe, ProbeError, Quality, VolumeReading};

use crate::dashboard::BatteryDetail;

pub(crate) mod state;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) mod linux_dbus;
#[cfg(target_os = "linux")]
use linux as native;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as native;
#[cfg(windows)]
pub(crate) use windows::{volume as windows_volume, windows_power_status};

#[cfg(not(any(windows, target_os = "linux")))]
mod native {
    use super::*;

    pub(super) const VOLUME_SOURCE: &str = "unsupported";
    pub(super) const BATTERY_SOURCE: &str = "unsupported";
    pub(super) const OS_FAMILY: &str = std::env::consts::OS;

    pub(super) fn volume() -> Probe<VolumeReading> {
        Err(ProbeError::new(
            Quality::Unsupported,
            "unsupported_platform",
        ))
    }

    pub(super) fn batteries() -> Vec<Probe<BatteryReading>> {
        vec![Err(ProbeError::new(
            Quality::Unsupported,
            "unsupported_platform",
        ))]
    }

    pub(super) fn battery_details() -> Vec<Probe<BatteryDetail>> {
        vec![Err(ProbeError::new(
            Quality::Unsupported,
            "unsupported_platform",
        ))]
    }

    pub(super) fn battery_power() -> Vec<Probe<Option<f64>>> {
        vec![Err(ProbeError::new(
            Quality::Unsupported,
            "unsupported_platform",
        ))]
    }

    pub(super) fn os_version() -> String {
        OS_FAMILY.into()
    }

    pub(super) fn power_and_profile() -> (PowerState, String) {
        (PowerState::Unknown, "unknown".into())
    }

    pub(super) fn temperature() -> TemperatureReading {
        TemperatureReading::missing(Quality::Unsupported, "unsupported", "unsupported_platform")
    }

    pub(super) type CpuSample = ();

    pub(super) fn sample_cpu_times() -> Option<CpuSample> {
        None
    }

    pub(super) fn external_cpu_busy(_before: &CpuSample, _after: &CpuSample) -> Option<f64> {
        None
    }

    pub(super) struct Guard;
    pub(super) fn install_cancel_guard(_flag: Arc<AtomicBool>) -> Guard {
        Guard
    }
    pub(super) fn os_cancel_requested() -> bool {
        false
    }
}

pub(crate) struct CancelGuard {
    _guard: native::Guard,
}

#[derive(Clone, Debug)]
pub(crate) struct CpuSample(Option<native::CpuSample>);

pub(crate) fn install_cancel_guard(flag: Arc<AtomicBool>) -> CancelGuard {
    CancelGuard {
        _guard: native::install_cancel_guard(flag),
    }
}

pub(crate) fn is_cancelled(flag: &AtomicBool) -> bool {
    flag.load(std::sync::atomic::Ordering::Relaxed) || native::os_cancel_requested()
}

pub(crate) fn sample_cpu_times() -> CpuSample {
    CpuSample(native::sample_cpu_times())
}

pub(crate) fn external_cpu_busy(before: &CpuSample, after: &CpuSample) -> Option<f64> {
    match (&before.0, &after.0) {
        (Some(a), Some(b)) => native::external_cpu_busy(a, b),
        _ => None,
    }
}

pub(crate) fn current_power_state() -> PowerState {
    native::power_and_profile().0
}

pub(crate) fn battery_details() -> (&'static str, Vec<Probe<BatteryDetail>>) {
    (native::BATTERY_SOURCE, native::battery_details())
}

pub(crate) fn battery_power() -> (&'static str, Vec<Probe<Option<f64>>>) {
    (native::BATTERY_SOURCE, native::battery_power())
}

pub(crate) fn system_volume() -> Probe<VolumeReading> {
    native::volume()
}

pub(crate) fn current_temperature() -> TemperatureReading {
    native::temperature()
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_power_profile() -> Option<String> {
    native::desktop_power_profile().or_else(native::firmware_power_profile)
}

#[cfg(target_os = "linux")]
pub(crate) use linux::cpu_governor;

pub(crate) fn benchmark_context(
    workload: &WorkloadSpec,
    initial_background_load: Option<f64>,
) -> SessionContext {
    let (power_source, profile) = native::power_and_profile();
    SessionContext {
        key: BaselineKey {
            hardware_epoch: hardware_epoch(),
            workload_id: workload.id.to_string(),
            workload_version: workload.version,
            config_id: workload.config_id.to_string(),
            os_family: native::OS_FAMILY.into(),
            power_source,
            profile,
            cache_mode: CacheMode::NotApplicable,
        },
        os_version: native::os_version(),
        driver_version: None,
        temperature: native::temperature(),
        background_cpu_busy: initial_background_load,
    }
}

fn hardware_epoch() -> String {
    let arch = std::env::consts::ARCH;
    let cpus = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(0);
    let model = cpu_model_slug();
    format!("{arch}:{cpus}:{model}")
}

fn cpu_model_slug() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        if let Some(raw) = x86_brand_string() {
            let slug = sanitize_slug(&raw);
            if !slug.is_empty() {
                return slug;
            }
        }
    }
    "unknown".into()
}

#[cfg(target_arch = "x86_64")]
fn x86_brand_string() -> Option<String> {
    use std::arch::x86_64::__cpuid;
    let max_ext = __cpuid(0x8000_0000).eax;
    if max_ext < 0x8000_0004 {
        return None;
    }
    let mut bytes = Vec::with_capacity(48);
    for leaf in 0x8000_0002..=0x8000_0004 {
        let res = __cpuid(leaf);
        for reg in [res.eax, res.ebx, res.ecx, res.edx] {
            bytes.extend_from_slice(&reg.to_le_bytes());
        }
    }
    let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8(bytes[..nul].to_vec()).ok()
}

fn sanitize_slug(input: &str) -> String {
    let mut out = String::new();
    let mut prev_underscore = false;
    for ch in input.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '-' {
            out.push(lower);
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

const CHECK_DEADLINE: Duration = Duration::from_secs(3);
static CHECK_WORKER_ACTIVE: AtomicBool = AtomicBool::new(false);

struct CheckWorker;

impl CheckWorker {
    fn acquire() -> Option<Self> {
        CHECK_WORKER_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(Self)
    }
}

impl Drop for CheckWorker {
    fn drop(&mut self) {
        CHECK_WORKER_ACTIVE.store(false, Ordering::Release);
    }
}

enum Reading {
    Volume(Probe<VolumeReading>),
    Batteries(Vec<Probe<BatteryReading>>),
}

pub(super) fn observe(sampled_at: &str) -> Vec<Observation> {
    let (send, receive) = mpsc::channel();
    let deadline = Instant::now() + CHECK_DEADLINE;
    // A driver can outlive the deadline. A repeat check must not stack another blocked worker.
    let worker = CheckWorker::acquire().map(|guard| {
        thread::Builder::new().spawn(move || {
            if send.send(Reading::Volume(native::volume())).is_ok() {
                let batteries = native::batteries();
                drop(guard);
                let _ = send.send(Reading::Batteries(batteries));
            }
        })
    });
    let mut volume = None;
    let mut batteries = None;
    let reason = match worker {
        None => "probe_worker_busy",
        Some(Err(_)) => "probe_worker_unavailable",
        Some(Ok(_)) => {
            let mut reason = "probe_unavailable";
            for _ in 0..2 {
                match receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(Reading::Volume(result)) => volume = Some(result),
                    Ok(Reading::Batteries(results)) => batteries = Some(results),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        reason = "probe_deadline";
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            reason
        }
    };
    let volume = volume.unwrap_or_else(|| Err(ProbeError::new(Quality::Unavailable, reason)));
    let batteries =
        batteries.unwrap_or_else(|| vec![Err(ProbeError::new(Quality::Unavailable, reason))]);
    let mut observations = vec![Observation::volume(
        volume,
        native::VOLUME_SOURCE,
        sampled_at.into(),
    )];
    observations.extend(batteries.into_iter().enumerate().map(|(index, result)| {
        Observation::battery(index + 1, result, native::BATTERY_SOURCE, sampled_at.into())
    }));
    observations
}
