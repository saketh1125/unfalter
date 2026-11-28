use std::io::{self, Write};

use clap::Subcommand;
use serde::Serialize;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

use crate::store::{self, SchedulerTelemetry};
use crate::{Failure, Payload, command_error, platform::state, write_json};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as native;
#[cfg(windows)]
pub(crate) mod windows;
#[cfg(windows)]
use windows as native;

#[cfg(not(any(windows, target_os = "linux")))]
mod native {
    use super::{JobStatus, PowerSource, ScheduleError};
    use std::path::Path;

    pub(super) fn enable(_: &Path, _: &str) -> Result<(), ScheduleError> {
        Err(ScheduleError::Unsupported)
    }
    pub(super) fn disable() -> Result<(), ScheduleError> {
        Err(ScheduleError::Unsupported)
    }
    pub(super) fn status() -> Result<JobStatus, ScheduleError> {
        Err(ScheduleError::Unsupported)
    }
    pub(super) fn power_for_session() -> Result<Option<PowerSource>, ScheduleError> {
        Err(ScheduleError::Unsupported)
    }
}

const AC_INTERVAL: i64 = 5 * 60;
const BATTERY_INTERVAL: i64 = 15 * 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PowerSource {
    Ac,
    Battery,
    Unknown,
}

impl PowerSource {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Ac => "ac",
            Self::Battery => "battery",
            Self::Unknown => "unknown",
        }
    }

    pub(super) fn interval_seconds(self) -> i64 {
        match self {
            Self::Ac => AC_INTERVAL,
            Self::Battery | Self::Unknown => BATTERY_INTERVAL,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum JobState {
    Absent,
    Enabled,
    Disabled,
}

#[derive(Serialize)]
struct JobStatus {
    state: JobState,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_result: Option<i32>,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ScheduleError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the user scheduler is unsupported or unavailable")]
    Unsupported,
    #[error("scheduler permission denied")]
    Denied,
    #[error("the existing job conflicts with Unfalter configuration")]
    Conflict,
    #[error("scheduler operation failed")]
    OperationFailed,
}

#[derive(Subcommand)]
pub(super) enum Action {
    /// Install the current-user light collection job.
    Enable,
    /// Remove the Unfalter light collection job.
    Disable,
    /// Read the native job state and effective collection cadence.
    Status,
}

#[derive(Serialize)]
struct ScheduleStatus {
    #[serde(flatten)]
    job: JobStatus,
    trigger_interval_seconds: i64,
    ac_interval_seconds: i64,
    battery_interval_seconds: i64,
    wake_system: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    telemetry: Option<SchedulerTelemetry>,
}

pub(super) fn run(
    request_id: &str,
    now: OffsetDateTime,
    action: Action,
    json: bool,
) -> io::Result<u8> {
    let result = match action {
        Action::Enable => enable(now),
        Action::Disable => native::disable(),
        Action::Status => Ok(()),
    };
    let job = match result.and_then(|()| native::status()) {
        Ok(job) => job,
        Err(error) => return command_error(request_id, json, failure(&error), &[]),
    };
    let telemetry = store::read_scheduler_telemetry().ok().flatten();
    if json {
        let status = ScheduleStatus {
            job,
            trigger_interval_seconds: AC_INTERVAL,
            ac_interval_seconds: AC_INTERVAL,
            battery_interval_seconds: BATTERY_INTERVAL,
            wake_system: false,
            telemetry,
        };
        write_json(request_id, "ok", Payload::Data(&status))?;
    } else {
        let mut out = io::stdout().lock();
        let state = match job.state {
            JobState::Absent => "not installed",
            JobState::Disabled => "disabled",
            JobState::Enabled => "enabled",
        };
        writeln!(out, "Light collection job is {state}.")?;
        if job.state == JobState::Enabled {
            writeln!(
                out,
                "Collection is due every {} minutes on AC and every {} minutes on battery or unknown power.",
                AC_INTERVAL / 60,
                BATTERY_INTERVAL / 60
            )?;
        }
        if let Some(result) = job.last_result {
            writeln!(out, "Last scheduler result: {result}.")?;
        }
        if let Some(telemetry) = telemetry {
            writeln!(
                out,
                "Scheduled telemetry: {} launches ({} saved, {} not_due, {} no_session).",
                telemetry.launch_count,
                telemetry.work_saved_count,
                telemetry.skipped_not_due_count,
                telemetry.skipped_no_session_count,
            )?;
        }
        out.flush()?;
    }
    Ok(0)
}

fn enable(now: OffsetDateTime) -> Result<(), ScheduleError> {
    let executable = std::env::current_exe()?;
    state::ensure_local(&executable)?;
    let start_boundary = (now + Duration::seconds(AC_INTERVAL))
        .replace_nanosecond(0)
        .map_err(io::Error::other)?
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    native::enable(&executable, &start_boundary)
}

pub(super) fn power_for_session() -> Result<Option<PowerSource>, ScheduleError> {
    native::power_for_session()
}

pub(super) fn next_eligible(last: Option<i64>, now: i64, power: PowerSource) -> Option<i64> {
    let last = last?;
    let elapsed = now.saturating_sub(last);
    let interval = power.interval_seconds();
    // A backward wall-clock adjustment admits one fresh snapshot with a corrected time.
    (0..interval)
        .contains(&elapsed)
        .then(|| last.saturating_add(interval))
}

#[derive(Serialize)]
struct Skip {
    reason: &'static str,
    attempted_at_unix: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_eligible_unix: Option<i64>,
}

pub(super) fn skip(
    request_id: &str,
    json: bool,
    attempted_at_unix: i64,
    reason: &'static str,
    next_eligible_unix: Option<i64>,
) -> io::Result<u8> {
    if json {
        let result = Skip {
            reason,
            attempted_at_unix,
            next_eligible_unix,
        };
        write_json(request_id, "skipped", Payload::Data(&result))?;
    } else {
        writeln!(io::stdout(), "Scheduled collection skipped ({reason}).")?;
    }
    Ok(0)
}

pub(super) fn failure(error: &ScheduleError) -> (u8, Failure) {
    match error {
        ScheduleError::Unsupported => unsupported(),
        ScheduleError::Denied => denied(),
        ScheduleError::Conflict => (
            6,
            Failure::new(
                "SCHEDULER_CONFLICT",
                "The existing job conflicts with Unfalter's configuration.",
            ),
        ),
        ScheduleError::Io(error) => match error.kind() {
            io::ErrorKind::PermissionDenied => denied(),
            io::ErrorKind::Unsupported => unsupported(),
            _ => unavailable(),
        },
        ScheduleError::OperationFailed => unavailable(),
    }
}

fn unsupported() -> (u8, Failure) {
    (
        4,
        Failure::new(
            "SCHEDULER_UNAVAILABLE",
            "This session has no supported user scheduler or local executable.",
        ),
    )
}

fn denied() -> (u8, Failure) {
    (
        3,
        Failure::new(
            "PERMISSION_DENIED",
            "Access to the user scheduler was denied.",
        ),
    )
}

fn unavailable() -> (u8, Failure) {
    (
        7,
        Failure::new("SCHEDULER_FAILED", "The user scheduler operation failed."),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ac_and_battery_have_separate_collection_intervals() {
        let last = Some(1000);
        assert_eq!(next_eligible(last, 1299, PowerSource::Ac), Some(1300));
        assert_eq!(next_eligible(last, 1300, PowerSource::Ac), None);
        assert_eq!(next_eligible(last, 1899, PowerSource::Battery), Some(1900));
        assert_eq!(next_eligible(last, 1900, PowerSource::Battery), None);
        assert_eq!(next_eligible(last, 1300, PowerSource::Unknown), Some(1900));
    }

    #[test]
    fn empty_history_or_reversed_clock_allows_a_fresh_collection() {
        assert_eq!(next_eligible(None, 1000, PowerSource::Ac), None);
        assert_eq!(next_eligible(Some(1001), 1000, PowerSource::Ac), None);
    }
}
