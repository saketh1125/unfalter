use std::io::{self, Write};
use std::path::Path;

use rusqlite::ErrorCode;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use unfalter_core::CheckData;

use crate::store::{self, Collector, Error, SavedCheck, ScheduledOutcome};
use crate::{
    Failure, Payload, Tier, check_status, command_error, platform, report, scheduler, write_json,
};

pub(super) fn collect(
    request_id: &str,
    now: OffsetDateTime,
    tier: Tier,
    json: bool,
    scheduled: bool,
) -> io::Result<u8> {
    if matches!(tier, Tier::Deep) {
        return command_error(
            request_id,
            json,
            (
                4,
                Failure::new("UNSUPPORTED_TIER", "Only light collection is available."),
            ),
            &[],
        );
    }
    let unix_time = now.unix_timestamp();
    let sampled_at_utc = now.format(&Rfc3339).map_err(io::Error::other)?;
    let scheduled_at = scheduled.then_some(unix_time);
    let power = if scheduled {
        match scheduler::power_for_session() {
            Ok(Some(power)) => Some(power),
            Ok(None) => {
                if let Ok(Some(collector)) = Collector::try_acquire_if_db_exists() {
                    let _ = collector.record_scheduled_skip(
                        ScheduledOutcome::SkippedNoSession,
                        &sampled_at_utc,
                        None,
                        "no_interactive_session",
                    );
                }
                return scheduler::skip(
                    request_id,
                    json,
                    unix_time,
                    "no_interactive_session",
                    None,
                );
            }
            Err(error) => return command_error(request_id, json, scheduler::failure(&error), &[]),
        }
    } else {
        None
    };
    let collector = match Collector::acquire() {
        Ok(collector) => collector,
        Err(error) => return collection_failure(request_id, json, scheduled_at, &error),
    };
    if let Some(power) = power {
        let last = match collector.latest_sample_unix() {
            Ok(last) => last,
            Err(error) => return collection_failure(request_id, json, scheduled_at, &error),
        };
        if let Some(next) = scheduler::next_eligible(last, unix_time, power) {
            let _ = collector.record_scheduled_skip(
                ScheduledOutcome::SkippedNotDue,
                &sampled_at_utc,
                Some(power.as_str()),
                "not_due",
            );
            return scheduler::skip(request_id, json, unix_time, "not_due", Some(next));
        }
    }
    let data = CheckData::assess(platform::observe(&sampled_at_utc));
    let status = match check_status(&data.observations) {
        Ok(status) => status.as_str(),
        Err(error) => return command_error(request_id, json, error, &data.observations),
    };
    let result = collector.save(
        &sampled_at_utc,
        unix_time,
        &data,
        power.map(scheduler::PowerSource::as_str),
    );
    drop(collector);
    let run_id = match result {
        Ok(run_id) => run_id,
        Err(error) => return collection_failure(request_id, json, scheduled_at, &error),
    };
    if json {
        let saved = SavedCheck {
            run_id,
            sampled_at_utc,
            data,
        };
        write_json(request_id, status, Payload::Data(&saved))?;
    } else {
        let mut output = io::stdout().lock();
        writeln!(output, "Saved collection {run_id}.")?;
        report::text(&mut output, &data, &sampled_at_utc, status)?;
        output.flush()?;
    }
    Ok(0)
}

fn collection_failure(
    request_id: &str,
    json: bool,
    scheduled_at: Option<i64>,
    error: &Error,
) -> io::Result<u8> {
    let failure = store_failure(error);
    if let Some(now) = scheduled_at
        && failure.0 == 5
    {
        return scheduler::skip(request_id, json, now, "history_busy", None);
    }
    command_error(request_id, json, failure, &[])
}

pub(super) fn export(request_id: &str) -> io::Result<u8> {
    let saved = match store::latest() {
        Ok(saved) => saved,
        Err(error) => return command_error(request_id, true, store_failure(&error), &[]),
    };
    match check_status(&saved.data.observations) {
        Ok(status) => {
            write_json(request_id, status.as_str(), Payload::Data(&saved))?;
            Ok(0)
        }
        Err(error) => command_error(request_id, true, error, &saved.data.observations),
    }
}

pub(super) fn report(request_id: &str, output: &Path) -> io::Result<u8> {
    let saved = match store::latest() {
        Ok(saved) => saved,
        Err(error) => return command_error(request_id, false, store_failure(&error), &[]),
    };
    let status = match check_status(&saved.data.observations) {
        Ok(status) => status.as_str(),
        Err(error) => return command_error(request_id, false, error, &[]),
    };
    if let Err(error) = report::save(output, &saved.data, &saved.sampled_at_utc, status) {
        let failure = match error.kind() {
            io::ErrorKind::AlreadyExists => (
                6,
                Failure::new("OUTPUT_EXISTS", "The report destination already exists."),
            ),
            io::ErrorKind::PermissionDenied => (
                3,
                Failure::new(
                    "PERMISSION_DENIED",
                    "The report destination cannot be written.",
                ),
            ),
            _ => (
                7,
                Failure::new(
                    "REPORT_WRITE_FAILED",
                    "The report could not be saved to the requested location.",
                ),
            ),
        };
        return command_error(request_id, false, failure, &[]);
    }
    writeln!(
        io::stdout(),
        "Saved report for collection {}.",
        saved.run_id
    )?;
    Ok(0)
}

pub(crate) fn store_failure(error: &Error) -> (u8, Failure) {
    match error {
        Error::Busy => busy(),
        Error::NoHistory => (
            6,
            Failure::new("NO_HISTORY", "Run unfalter collect --tier light first."),
        ),
        Error::Incompatible => (
            6,
            Failure::new(
                "INCOMPATIBLE_HISTORY",
                "The history database format is unsupported.",
            ),
        ),
        Error::AlreadyValidated => (
            6,
            Failure::new(
                "BASELINE_ALREADY_VALIDATED",
                "A validated baseline already exists for this context. Pass --recalibrate to start a replacement candidate.",
            ),
        ),
        Error::MigrationBackupFailed => (
            7,
            Failure::new(
                "MIGRATION_BACKUP_FAILED",
                "Could not verify a SQLite backup before migration; existing history was preserved.",
            ),
        ),
        Error::AtCapacity => full(),
        Error::Io(error) if error.kind() == io::ErrorKind::PermissionDenied => denied(),
        Error::Io(error) if error.kind() == io::ErrorKind::Unsupported => (
            4,
            Failure::new(
                "UNSUPPORTED_STORAGE",
                "History requires a supported local filesystem.",
            ),
        ),
        Error::Io(error) if error.kind() == io::ErrorKind::StorageFull => full(),
        Error::Sql(error) => match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => busy(),
            Some(ErrorCode::DiskFull) => full(),
            Some(ErrorCode::PermissionDenied | ErrorCode::ReadOnly) => denied(),
            _ => unavailable(),
        },
        _ => unavailable(),
    }
}

fn busy() -> (u8, Failure) {
    (
        5,
        Failure::new(
            "HISTORY_BUSY",
            "Another process is using history. Try again later.",
        ),
    )
}

fn full() -> (u8, Failure) {
    (
        7,
        Failure::new(
            "STORAGE_FULL",
            "There is no free space in the history storage budget.",
        ),
    )
}

fn denied() -> (u8, Failure) {
    (
        3,
        Failure::new("PERMISSION_DENIED", "Access to local history was denied."),
    )
}

fn unavailable() -> (u8, Failure) {
    (
        7,
        Failure::new(
            "HISTORY_UNAVAILABLE",
            "Local history could not be read or written.",
        ),
    )
}
