use std::io;

use clap::{Subcommand, ValueEnum};

use crate::{Failure, command_error};

#[cfg(windows)]
mod journal;
#[cfg(windows)]
mod private;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub(super) fn journal_status() -> &'static str {
    windows::requester()
        .and_then(|owner| journal::status(&owner))
        .unwrap_or("unavailable")
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// Save an exact, expiring proposal for the Windows lab fixture.
    Plan {
        action: Action,
        target: String,
        #[arg(long)]
        json: bool,
    },
    /// Confirm and apply an exact saved proposal.
    Apply {
        plan_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Confirm and restore the prior state of a verified operation.
    Undo {
        operation_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Reconcile an interrupted operation using live readback.
    Recover {
        operation_id: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Action {
    DisableStartupEntry,
}

pub(super) fn run(command: Command, request_id: &str) -> io::Result<u8> {
    let json = match &command {
        Command::Plan { json, .. }
        | Command::Apply { json, .. }
        | Command::Undo { json, .. }
        | Command::Recover { json, .. } => *json,
    };

    #[cfg(windows)]
    {
        match execute(command) {
            Ok(output) => output.write(request_id, json),
            Err(error) => command_error(request_id, json, error.cli(), &[]),
        }
    }

    #[cfg(not(windows))]
    command_error(
        request_id,
        json,
        (
            4,
            Failure::new("UNSUPPORTED", "Startup recovery requires Windows."),
        ),
        &[],
    )
}

#[cfg(windows)]
pub use workflow::desktop;
#[cfg(windows)]
use workflow::*;

#[cfg(windows)]
mod workflow {
    use std::io::{self, BufRead, IsTerminal, Read, Write};

    use serde::Serialize;
    use time::OffsetDateTime;
    use unfalter_core::recovery::{Intent, Readback, TaskState, valid_id};

    use super::{Action, Command, Failure, journal::Journal, private, windows};
    use crate::scheduler::ScheduleError;
    use crate::{Payload, write_json};

    pub mod desktop;

    #[derive(Debug, thiserror::Error)]
    pub(super) enum Error {
        #[error("permission denied")]
        Denied,
        #[error("unsupported startup target")]
        UnsupportedTarget,
        #[error("invalid identifier")]
        InvalidId,
        #[error("missing operation or plan")]
        Missing,
        #[error("expired or unauthorized intent")]
        Expired,
        #[error("target changed")]
        Changed,
        #[error("confirmation declined")]
        Declined,
        #[error("recovery journal busy")]
        Busy,
        #[error("reconciliation required")]
        Pending,
        #[error("invalid recovery journal")]
        InvalidJournal,
        #[error("native Task Scheduler operation failed")]
        Native,
        #[error(transparent)]
        Io(#[from] io::Error),
        #[error(transparent)]
        Sql(#[from] rusqlite::Error),
        #[error(transparent)]
        Data(#[from] serde_json::Error),
    }

    impl From<ScheduleError> for Error {
        fn from(error: ScheduleError) -> Self {
            match error {
                ScheduleError::Denied => Self::Denied,
                ScheduleError::Unsupported | ScheduleError::Conflict => Self::UnsupportedTarget,
                ScheduleError::Io(error) => Self::Io(error),
                ScheduleError::OperationFailed => Self::Native,
            }
        }
    }

    impl Error {
        pub(super) fn cli(&self) -> (u8, Failure) {
            match self {
                Self::InvalidId => (2, Failure::new("INVALID_INPUT", "Expected a recovery ID.")),
                Self::Denied => (
                    3,
                    Failure::new("PERMISSION_DENIED", "Use the owning, non-elevated account."),
                ),
                Self::Io(error) if error.kind() == io::ErrorKind::PermissionDenied => (
                    3,
                    Failure::new(
                        "PERMISSION_DENIED",
                        "The task or recovery journal is inaccessible.",
                    ),
                ),
                Self::UnsupportedTarget => (
                    4,
                    Failure::new(
                        "UNSUPPORTED_TARGET",
                        "The target is outside the reviewed lab policy.",
                    ),
                ),
                Self::Busy => (
                    5,
                    Failure::new(
                        "RECOVERY_BUSY",
                        "Another recovery command holds the journal.",
                    ),
                ),
                Self::Missing => (
                    6,
                    Failure::new(
                        "RECOVERY_NOT_FOUND",
                        "The target, unused plan, or eligible operation was not found.",
                    ),
                ),
                Self::Expired => (
                    6,
                    Failure::new(
                        "PLAN_EXPIRED",
                        "The plan is expired or unavailable for this user.",
                    ),
                ),
                Self::Changed => (
                    6,
                    Failure::new(
                        "TARGET_CHANGED",
                        "The required live state changed. Review the target and create a new plan.",
                    ),
                ),
                Self::Declined => (
                    6,
                    Failure::new(
                        "CONFIRMATION_REQUIRED",
                        "Exact confirmation in an interactive terminal is required.",
                    ),
                ),
                Self::Pending => (
                    6,
                    Failure::new(
                        "RECOVERY_PENDING",
                        "Reconcile the interrupted operation before changing this target.",
                    ),
                ),
                Self::Native => (
                    7,
                    Failure::new("RECOVERY_NATIVE_ERROR", "The native task operation failed."),
                ),
                Self::InvalidJournal | Self::Io(_) | Self::Sql(_) | Self::Data(_) => (
                    7,
                    Failure::new(
                        "RECOVERY_JOURNAL_ERROR",
                        "Could not verify or update the recovery journal.",
                    ),
                ),
            }
        }
    }

    #[derive(Serialize)]
    pub(super) struct Proposal {
        plan_id: String,
        target: String,
        action: &'static str,
        enabled_before: bool,
        intended_enabled: bool,
        expires_at_unix: i64,
    }

    #[derive(Serialize)]
    pub(super) struct Receipt {
        operation_id: String,
        undo_for: Option<String>,
        readback: Readback,
        execution: &'static str,
        functional_verification: &'static str,
        performance_outcome: &'static str,
        prior_boot_observations: u32,
        later_boot_observations: u32,
    }

    impl Receipt {
        fn new(intent: &Intent, readback: Readback, native_success: Option<bool>) -> Self {
            Self {
                operation_id: intent.id.clone(),
                undo_for: intent.undo_for.clone(),
                readback,
                execution: match native_success {
                    Some(true) => "native_call_completed",
                    Some(false) => "native_call_unconfirmed",
                    None => "reconciled",
                },
                functional_verification: "unavailable",
                performance_outcome: "pending",
                prior_boot_observations: 0,
                later_boot_observations: 0,
            }
        }
    }

    #[derive(Serialize)]
    #[serde(untagged)]
    pub(super) enum Output {
        Plan(Proposal),
        Receipts { receipts: Vec<Receipt> },
    }

    impl Output {
        pub(super) fn write(&self, request_id: &str, json: bool) -> io::Result<u8> {
            let complete = match self {
                Self::Plan(_) => true,
                Self::Receipts { receipts } => receipts.iter().all(|r| {
                    (r.execution == "reconciled" && r.readback != Readback::ManualRecovery)
                        || (r.execution == "native_call_completed"
                            && r.readback == Readback::Verified)
                }),
            };
            if json {
                let status = if complete { "ok" } else { "partial" };
                write_json(request_id, status, Payload::Data(self))?;
            } else {
                let mut stdout = io::stdout().lock();
                match self {
                    Self::Plan(plan) => {
                        writeln!(stdout, "Saved plan {} for {}.", plan.plan_id, plan.target)?;
                    }
                    Self::Receipts { receipts } if receipts.is_empty() => {
                        writeln!(stdout, "No interrupted operations.")?;
                    }
                    Self::Receipts { receipts } => {
                        for receipt in receipts {
                            writeln!(
                                stdout,
                                "Operation {} readback: {:?}. Functional verification {}; performance {}.",
                                receipt.operation_id,
                                receipt.readback,
                                receipt.functional_verification,
                                receipt.performance_outcome
                            )?;
                        }
                    }
                }
                stdout.flush()?;
            }
            Ok(if complete { 0 } else { 7 })
        }
    }

    pub(super) fn execute(command: Command) -> Result<Output, Error> {
        let owner = windows::requester()?;
        match command {
            Command::Plan {
                action: Action::DisableStartupEntry,
                target,
                ..
            } => {
                let state = windows::inspect(&owner, &target)?;
                if !state.enabled {
                    return Err(Error::Changed);
                }
                let journal = journal(&owner)?;
                let intent = Intent::new(journal.new_id()?, state, None, now())
                    .ok_or(Error::InvalidJournal)?;
                journal.save_plan(&intent)?;
                Ok(Output::Plan(Proposal {
                    action: "disable-startup-entry",
                    target: intent.before.identity.path.clone(),
                    enabled_before: intent.before.enabled,
                    intended_enabled: intent.intended_enabled(),
                    expires_at_unix: intent.expires_at,
                    plan_id: intent.id,
                }))
            }
            Command::Apply { plan_id, .. } => {
                check_id(&plan_id)?;
                let mut journal = journal(&owner)?;
                let intent = journal.plan(&plan_id)?;
                apply(&mut journal, &owner, intent)
            }
            Command::Undo { operation_id, .. } => {
                check_id(&operation_id)?;
                let mut journal = journal(&owner)?;
                let before = journal.undo_source(&operation_id, &owner)?;
                let intent = Intent::new(journal.new_id()?, before, Some(operation_id), now())
                    .ok_or(Error::InvalidJournal)?;
                apply(&mut journal, &owner, intent)
            }
            Command::Recover { operation_id, .. } => {
                if let Some(id) = &operation_id {
                    check_id(id)?;
                }
                recover(
                    &mut journal(&owner)?,
                    &owner,
                    operation_id.as_deref(),
                    |target| windows::inspect(&owner, target),
                )
            }
        }
    }

    fn journal(owner: &str) -> Result<Journal, Error> {
        Journal::open(&private::directory(owner)?, owner)
    }

    fn apply(journal: &mut Journal, owner: &str, intent: Intent) -> Result<Output, Error> {
        apply_to(
            journal,
            owner,
            intent,
            |target| windows::inspect(owner, target),
            confirm,
            windows::change,
        )
    }

    fn apply_to(
        journal: &mut Journal,
        owner: &str,
        intent: Intent,
        inspect: impl Fn(&str) -> Result<TaskState, Error>,
        approve: impl FnOnce(&Intent) -> Result<(), Error>,
        change: impl FnOnce(&Intent) -> Result<(), Error>,
    ) -> Result<Output, Error> {
        revalidate(owner, &intent, &inspect)?;
        journal.check_available(&intent)?;
        approve(&intent)?;
        revalidate(owner, &intent, &inspect)?;
        let authorized_at = now();
        if !intent.is_current(owner, authorized_at) {
            return Err(Error::Expired);
        }
        journal.prepare(&intent, authorized_at)?;
        let native_success = if intent.is_current(owner, now()) {
            change(&intent).is_ok()
        } else {
            false
        };
        let observed = inspect(&intent.before.identity.path).ok();
        let result = journal.readback(&intent, observed.as_ref(), now(), Some(native_success))?;
        Ok(Output::Receipts {
            receipts: vec![Receipt::new(&intent, result, Some(native_success))],
        })
    }

    fn recover(
        journal: &mut Journal,
        owner: &str,
        operation_id: Option<&str>,
        inspect: impl Fn(&str) -> Result<TaskState, Error>,
    ) -> Result<Output, Error> {
        let pending = journal.unresolved(owner, operation_id)?;
        if pending.is_empty() && operation_id.is_some() {
            return Err(Error::Missing);
        }
        let mut receipts = Vec::new();
        for intent in pending {
            let observed = inspect(&intent.before.identity.path).ok();
            let result = journal.readback(&intent, observed.as_ref(), now(), None)?;
            receipts.push(Receipt::new(&intent, result, None));
        }
        Ok(Output::Receipts { receipts })
    }

    fn revalidate(
        owner: &str,
        intent: &Intent,
        inspect: &impl Fn(&str) -> Result<TaskState, Error>,
    ) -> Result<(), Error> {
        if !intent.is_current(owner, now()) {
            return Err(Error::Expired);
        }
        let state: TaskState =
            inspect(&intent.before.identity.path).map_err(|error| match error {
                Error::UnsupportedTarget | Error::Missing => Error::Changed,
                error => error,
            })?;
        if state != intent.before {
            return Err(Error::Changed);
        }
        Ok(())
    }

    fn confirm(intent: &Intent) -> Result<(), Error> {
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Err(Error::Declined);
        }
        let token = format!("AUTHORIZE {}", intent.id);
        let mut stderr = io::stderr().lock();
        let action = if intent.undo_for.is_some() {
            "Restore startup entry"
        } else {
            "Disable startup entry"
        };
        writeln!(stderr, "{action} {}.", intent.before.identity.path)?;
        writeln!(
            stderr,
            "Owner: current Windows user ({}).",
            intent.requester
        )?;
        writeln!(
            stderr,
            "Reviewed lab action: Windows System32 whoami.exe at this user's logon."
        )?;
        writeln!(
            stderr,
            "Enabled: {} -> {}. Only this flag changes. Expiry: {} (UTC Unix seconds).",
            intent.before.enabled,
            intent.intended_enabled(),
            intent.expires_at
        )?;
        if let Some(original) = &intent.undo_for {
            writeln!(
                stderr,
                "Restores the exact prior flag from operation {original}."
            )?;
        } else {
            writeln!(
                stderr,
                "The task will stop running at logon. Undo needs a new confirmation."
            )?;
        }
        writeln!(stderr, "Type {token} to proceed:")?;
        stderr.flush()?;
        drop(stderr);
        let mut answer = String::new();
        io::stdin().lock().take(64).read_line(&mut answer)?;
        if answer.trim_end_matches(['\r', '\n']) != token {
            return Err(Error::Declined);
        }
        Ok(())
    }

    fn check_id(id: &str) -> Result<(), Error> {
        if !valid_id(id) {
            return Err(Error::InvalidId);
        }
        Ok(())
    }

    fn now() -> i64 {
        OffsetDateTime::now_utc().unix_timestamp()
    }

    #[cfg(test)]
    mod tests;
}
