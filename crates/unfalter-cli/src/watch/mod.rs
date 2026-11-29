use std::io;

use crate::{Failure, command_error};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use self::linux as native;
#[cfg(target_os = "linux")]
pub(crate) use self::linux::linux_pressure_avg10;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use self::windows as native;
#[cfg(windows)]
pub(crate) use self::windows::physical_memory;

#[cfg(any(target_os = "linux", windows))]
use {
    crate::{Payload, platform, write_json},
    serde::Serialize,
    std::io::Write,
    std::sync::{Arc, atomic::AtomicBool},
    std::time::{Duration, Instant},
    time::{OffsetDateTime, format_description::well_known::Rfc3339},
    unfalter_core::{Observation, Quality},
};

#[cfg(any(target_os = "linux", windows))]
#[derive(Serialize)]
struct Sample {
    #[serde(flatten)]
    observation: Observation,
    #[serde(skip_serializing_if = "Option::is_none")]
    interval_seconds: Option<u8>,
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

    #[cfg(any(target_os = "linux", windows))]
    {
        sample_until_deadline(request_id, duration, json)
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    command_error(
        request_id,
        json,
        (
            4,
            Failure::new("UNSUPPORTED", "Memory watch requires Windows or Linux."),
        ),
        &[],
    )
}

#[cfg(any(target_os = "linux", windows))]
fn sample_until_deadline(request_id: &str, duration: u16, json: bool) -> io::Result<u8> {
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
        let observation = memory_observation(format!("memory-{sample_number}"), sampled_at_utc);
        let quality = observation.quality;
        let value = observation.value;
        let Some(value) = value else {
            let (code, failure) = match quality {
                Quality::Denied => (
                    3,
                    Failure::new(
                        "PERMISSION_DENIED",
                        "Permission denied for the native memory source.",
                    ),
                ),
                Quality::Absent | Quality::Unsupported => (
                    4,
                    Failure::new("UNSUPPORTED", "The native memory source is unsupported."),
                ),
                _ => (
                    7,
                    Failure::new(
                        "NO_USABLE_EVIDENCE",
                        "The native memory source did not yield a usable measurement.",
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
                    interval_seconds: native::INTERVAL_SECONDS,
                }),
            )?;
        } else {
            let mut output = io::stdout().lock();
            writeln!(
                output,
                "{}  {}: {value} {}",
                observation.sampled_at_utc,
                native::LABEL,
                native::UNIT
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

#[cfg(any(target_os = "linux", windows))]
pub(super) fn memory_observation(id: String, sampled_at_utc: String) -> Observation {
    let (quality, value, reason) = match native::sample() {
        Ok(value) => (Quality::Valid, Some(value), None),
        Err(error) => (error.quality, None, Some(error.reason)),
    };
    Observation {
        id,
        metric_id: native::METRIC_ID.into(),
        entity_id: "system".into(),
        sampled_at_utc,
        source: native::SOURCE.into(),
        quality,
        capability: quality.into(),
        unit: native::UNIT.into(),
        value,
        numerator: None,
        denominator: None,
        input_unit: None,
        reason: reason.map(Into::into),
    }
}
