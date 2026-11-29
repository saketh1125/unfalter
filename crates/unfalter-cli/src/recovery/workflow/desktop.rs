//! Windows desktop access to the explicitly enabled recovery lab.

use rusqlite::Connection;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    Error, Intent, Output, Readback, TaskState, apply_to, check_id, journal, now, recover, windows,
};
use crate::recovery::journal as ledger;

/// Observed state of the one current-user logon fixture.
#[derive(serde::Serialize)]
pub struct Status {
    pub task_path: String,
    pub state: &'static str,
    pub undo_id: Option<String>,
    pub needs_reconcile: bool,
}

/// The exact intent presented to the user before either flag change.
pub struct Prompt {
    pub plan_id: String,
    pub task_path: String,
    pub restoring: bool,
    pub expires_at_unix: i64,
    pub expires_at_utc: String,
}

struct Fixture {
    owner: String,
    path: String,
    #[cfg(test)]
    directory: Option<std::path::PathBuf>,
}

impl Fixture {
    fn current() -> Result<Self, Error> {
        let owner = windows::requester()?;
        Ok(Self {
            path: format!("\\Unfalter-Recovery-Lab-{owner}"),
            owner,
            #[cfg(test)]
            directory: None,
        })
    }

    fn read_journal(&self) -> Result<Option<Connection>, Error> {
        #[cfg(test)]
        if let Some(directory) = &self.directory {
            return ledger::Journal::read_only_fixture(directory);
        }
        ledger::read_only(&self.owner)
    }

    fn write_journal(&self) -> Result<ledger::Journal, Error> {
        #[cfg(test)]
        if let Some(directory) = &self.directory {
            return ledger::Journal::open_fixture(directory);
        }
        journal(&self.owner)
    }

    fn history(&self, live: Option<&TaskState>) -> Result<(bool, Option<String>), Error> {
        let read_history = || {
            let Some(db) = self.read_journal()? else {
                return Ok((false, None));
            };
            if ledger::needs_reconciliation(&db, &self.owner)? {
                return Ok((true, None));
            }
            let undo = live
                .map(|state| ledger::latest_undo(&db, &self.owner, state))
                .transpose()?
                .flatten();
            Ok((false, undo))
        };
        match read_history() {
            // SQLite needs a writable connection to finish an interrupted transaction.
            Err(Error::Sql(rusqlite::Error::SqliteFailure(error, _)))
                if error.extended_code == rusqlite::ffi::SQLITE_READONLY_ROLLBACK =>
            {
                Ok((true, None))
            }
            result => result,
        }
    }
}

/// Read live eligibility and journal state without creating a recovery journal.
pub fn status() -> Result<Status, &'static str> {
    Fixture::current()
        .and_then(|fixture| inspect_status(&fixture))
        .map_err(message)
}

fn inspect_status(fixture: &Fixture) -> Result<Status, Error> {
    let Fixture { owner, path, .. } = fixture;
    // An unsafe or unreadable task still needs to leave reconciliation available.
    let live = windows::inspect(owner, path).ok();
    let (needs_reconcile, undo_id) = fixture.history(live.as_ref())?;

    Ok(Status {
        task_path: path.clone(),
        state: match live {
            Some(live) if live.enabled => "enabled",
            Some(_) => "disabled",
            None => "unavailable",
        },
        undo_id,
        needs_reconcile,
    })
}

/// Ask for foreground approval and, if approved, disable the reviewed fixture.
pub fn disable(approve: impl FnOnce(&Prompt) -> bool) -> Result<&'static str, &'static str> {
    result(Fixture::current().and_then(|fixture| disable_fixture(&fixture, approve)))
}

fn disable_fixture(
    fixture: &Fixture,
    approve: impl FnOnce(&Prompt) -> bool,
) -> Result<Output, Error> {
    let Fixture { owner, path, .. } = fixture;
    let before = windows::inspect(owner, path)?;
    if !before.enabled {
        return Err(Error::Changed);
    }
    if fixture.history(None)?.0 {
        return Err(Error::Pending);
    }

    // No on-disk journal is needed to present an exact, expiring intent.
    let id = ledger::new_id(&Connection::open_in_memory()?)?;
    let intent = Intent::new(id, before, None, now()).ok_or(Error::InvalidJournal)?;
    confirm(&intent, approve)?;
    let mut journal = fixture.write_journal()?;
    super::revalidate(owner, &intent, &|target| windows::inspect(owner, target))?;
    journal.check_available(&intent)?;
    journal.save_plan(&intent)?;
    apply_to(
        &mut journal,
        owner,
        intent,
        |target| windows::inspect(owner, target),
        // This is the same immutable intent that the foreground prompt approved.
        |_| Ok(()),
        windows::change,
    )
}

/// Ask for fresh foreground approval to restore the last matching disable.
pub fn undo(
    operation_id: &str,
    approve: impl FnOnce(&Prompt) -> bool,
) -> Result<&'static str, &'static str> {
    result(Fixture::current().and_then(|fixture| undo_fixture(&fixture, operation_id, approve)))
}

fn undo_fixture(
    fixture: &Fixture,
    operation_id: &str,
    approve: impl FnOnce(&Prompt) -> bool,
) -> Result<Output, Error> {
    check_id(operation_id)?;
    let Fixture { owner, path, .. } = fixture;
    if fixture.read_journal()?.is_none() {
        return Err(Error::Missing);
    }
    let mut journal = fixture.write_journal()?;
    let live = windows::inspect(owner, path)?;
    if journal.latest_undo(owner, &live)?.as_deref() != Some(operation_id) {
        return Err(Error::Changed);
    }
    let intent = Intent::new(
        journal.new_id()?,
        live,
        Some(operation_id.to_owned()),
        now(),
    )
    .ok_or(Error::InvalidJournal)?;
    apply_to(
        &mut journal,
        owner,
        intent,
        |target| windows::inspect(owner, target),
        |intent| confirm(intent, approve),
        windows::change,
    )
}

/// Record the current state of interrupted operations without replaying them.
pub fn reconcile() -> Result<&'static str, &'static str> {
    Fixture::current()
        .and_then(|fixture| reconcile_fixture(&fixture))
        .map_err(message)
}

fn reconcile_fixture(fixture: &Fixture) -> Result<&'static str, Error> {
    let owner = &fixture.owner;
    if !fixture.history(None)?.0 {
        return Ok("no_pending");
    }
    let mut journal = fixture.write_journal()?;
    let output = recover(&mut journal, owner, None, |target| {
        windows::inspect(owner, target)
    })?;
    match output {
        Output::Receipts { receipts } if receipts.is_empty() => Ok("no_pending"),
        Output::Receipts { receipts }
            if receipts
                .iter()
                .any(|receipt| receipt.readback == Readback::ManualRecovery) =>
        {
            Ok("manual_recovery")
        }
        Output::Receipts { .. } => Ok("reconciled"),
        Output::Plan(_) => Err(Error::InvalidJournal),
    }
}

fn confirm(intent: &Intent, approve: impl FnOnce(&Prompt) -> bool) -> Result<(), Error> {
    let expires_at_utc = OffsetDateTime::from_unix_timestamp(intent.expires_at)
        .map_err(|_| Error::InvalidJournal)?
        .format(&Rfc3339)
        .map_err(|_| Error::InvalidJournal)?;
    approve(&Prompt {
        plan_id: intent.id.clone(),
        task_path: intent.before.identity.path.clone(),
        restoring: intent.undo_for.is_some(),
        expires_at_unix: intent.expires_at,
        expires_at_utc,
    })
    .then_some(())
    .ok_or(Error::Declined)
}

fn result(output: Result<Output, Error>) -> Result<&'static str, &'static str> {
    let readback = match output {
        Ok(Output::Receipts { receipts }) if receipts.len() == 1 => receipts[0].readback,
        Ok(_) => return Err(message(Error::InvalidJournal)),
        Err(Error::Declined) => return Ok("cancelled"),
        Err(error) => return Err(message(error)),
    };
    Ok(match readback {
        Readback::Verified => "verified",
        Readback::Unchanged => "unchanged",
        Readback::ManualRecovery => "manual_recovery",
    })
}

fn message(error: Error) -> &'static str {
    error.cli().1.message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an explicitly designated disposable native logon fixture"]
    fn native_fixture_desktop_declines_then_verifies_disable_and_fresh_undo() {
        let mut fixture = Fixture::current().unwrap();
        assert_eq!(
            std::env::var("UNFALTER_TEST_RECOVERY_TARGET").as_deref(),
            Ok(fixture.path.as_str()),
            "set the disposable lab fixture path explicitly"
        );
        let directory = tempfile::tempdir().unwrap();
        fixture.directory = Some(directory.path().to_owned());
        let before = windows::inspect(&fixture.owner, &fixture.path).unwrap();
        assert!(before.enabled);
        assert!(matches!(
            windows::inspect(
                &fixture.owner,
                "\\Microsoft\\Windows\\Defrag\\ScheduledDefrag"
            ),
            Err(Error::UnsupportedTarget)
        ));
        assert_eq!(inspect_status(&fixture).unwrap().state, "enabled");
        assert_eq!(reconcile_fixture(&fixture).unwrap(), "no_pending");
        assert!(fixture.read_journal().unwrap().is_none());
        assert_eq!(
            result(disable_fixture(&fixture, |prompt| {
                assert_eq!(prompt.task_path, fixture.path);
                assert!(!prompt.restoring);
                false
            })),
            Ok("cancelled")
        );
        assert_eq!(
            windows::inspect(&fixture.owner, &fixture.path).unwrap(),
            before
        );
        assert!(fixture.read_journal().unwrap().is_none());

        let mut approval_id = String::new();
        let applied = result(disable_fixture(&fixture, |prompt| {
            approval_id.clone_from(&prompt.plan_id);
            true
        }));
        let restored = (|| {
            let status = inspect_status(&fixture)?;
            let id = status.undo_id.ok_or(Error::Missing)?;
            let exact = status.state == "disabled" && id == approval_id && !status.needs_reconcile;
            let undone = result(undo_fixture(&fixture, &id, |prompt| {
                prompt.plan_id != id && prompt.restoring && prompt.task_path == fixture.path
            }));
            Ok::<_, Error>((exact, undone, inspect_status(&fixture)?))
        })();
        // Attempt to restore the original flag even if a receipt assertion would fail.
        if let Ok(live) = windows::inspect(&fixture.owner, &fixture.path)
            && !live.enabled
            && live.identity == before.identity
        {
            let fallback = Intent::new("a".repeat(32), live, Some("b".repeat(32)), now()).unwrap();
            windows::change(&fallback).unwrap();
        }
        assert_eq!(applied, Ok("verified"));
        let (matched_disable, undone, status) = restored.unwrap();
        assert!(matched_disable);
        assert_eq!(undone, Ok("verified"));
        assert_eq!(status.state, "enabled");
        assert!(status.undo_id.is_none());
        assert_eq!(
            windows::inspect(&fixture.owner, &fixture.path).unwrap(),
            before
        );
    }
}
