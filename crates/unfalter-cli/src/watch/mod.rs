use std::io;

use crate::{Failure, command_error};

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
use {
    crate::{Payload, platform, write_json},
    serde::Serialize,
    std::io::Write,
    std::sync::{Arc, atomic::AtomicBool},
    std::time::{Duration, Instant},
    time::{OffsetDateTime, format_description::well_known::Rfc3339},
    unfalter_core::{Observation, Quality},
};

#[cfg(target_os = "linux")]
const METRIC_ID: &str = "linux.memory.psi.some.avg10";
#[cfg(target_os = "linux")]
const SOURCE: &str = "linux.proc_pressure_memory";
#[cfg(target_os = "linux")]
const INTERVAL_SECONDS: u8 = 10;

#[cfg(target_os = "linux")]
#[derive(Serialize)]
struct Sample {
    #[serde(flatten)]
    observation: Observation,
    interval_seconds: u8,
}

pub(super) fn run(request_id: &str, duration: u16, json: bool) -> io::Result<u8> {
    if !(1..=600).contains(&duration) {
        return command_error(
            request_id,
            json,
            (
                2,
                Failure::new("INVALID_INPUT", "Watch duration must be 1 to 600 seconds."),
            ),
            &[],
        );
    }

    #[cfg(target_os = "linux")]
    {
        run_linux(request_id, duration, json)
    }

    #[cfg(not(target_os = "linux"))]
    command_error(
        request_id,
        json,
        (
            4,
            Failure::new("UNSUPPORTED", "Memory pressure watch requires Linux PSI."),
        ),
        &[],
    )
}

#[cfg(target_os = "linux")]
fn run_linux(request_id: &str, duration: u16, json: bool) -> io::Result<u8> {
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let _guard = platform::install_cancel_guard(Arc::clone(&cancel_flag));
    let cadence = Duration::from_secs(1);
    let mut next = Instant::now();
    let deadline = next + Duration::from_secs(u64::from(duration));
    let mut sample_number = 0;

    loop {
        if platform::is_cancelled(&cancel_flag) {
            return command_error(
                request_id,
                json,
                (7, Failure::new("CANCELLED", "Watch was cancelled.")),
                &[],
            );
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(0);
        }
        if now < next {
            std::thread::sleep((next.min(deadline) - now).min(Duration::from_millis(100)));
            continue;
        }

        sample_number += 1;
        let sampled_at_utc = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .map_err(io::Error::other)?;
        let (quality, value, reason) = match linux::memory_pressure() {
            Ok(value) => (Quality::Valid, Some(value), None),
            Err(error) => (error.quality, None, Some(error.reason)),
        };
        let observation = Observation {
            id: format!("memory-pressure-{sample_number}"),
            metric_id: METRIC_ID.into(),
            entity_id: "system".into(),
            sampled_at_utc,
            source: SOURCE.into(),
            quality,
            capability: quality.into(),
            unit: "percent".into(),
            value,
            numerator: None,
            denominator: None,
            input_unit: None,
            reason: reason.map(Into::into),
        };
        let Some(value) = value else {
            let (code, failure) = match quality {
                Quality::Denied => (
                    3,
                    Failure::new(
                        "PERMISSION_DENIED",
                        "Permission denied for the Linux PSI source.",
                    ),
                ),
                Quality::Absent | Quality::Unsupported => (
                    4,
                    Failure::new("UNSUPPORTED", "The Linux PSI source is unavailable."),
                ),
                _ => (
                    7,
                    Failure::new(
                        "NO_USABLE_EVIDENCE",
                        "The Linux PSI source did not yield a usable measurement.",
                    ),
                ),
            };
            return command_error(request_id, json, (code, failure), &[observation]);
        };

        if json {
            write_json(
                request_id,
                "ok",
                Payload::Data(&Sample {
                    observation,
                    interval_seconds: INTERVAL_SECONDS,
                }),
            )?;
        } else {
            let mut output = io::stdout().lock();
            writeln!(
                output,
                "{}  Memory PSI (some, {INTERVAL_SECONDS} s): {value:.2}%",
                observation.sampled_at_utc
            )?;
            output.flush()?;
        }

        next += cadence;
        let after_sample = Instant::now();
        if next <= after_sample {
            next = after_sample + cadence;
        }
    }
}
