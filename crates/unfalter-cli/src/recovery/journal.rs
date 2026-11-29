use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use unfalter_core::recovery::{Intent, Readback, TaskState};

use super::Error;

const SCHEMA: &str = "
CREATE TABLE plans (
    id TEXT PRIMARY KEY,
    proposal TEXT NOT NULL,
    consumed INTEGER NOT NULL CHECK (consumed IN (0, 1))
) STRICT;
CREATE TABLE operations (
    id TEXT PRIMARY KEY,
    requester TEXT NOT NULL,
    target TEXT NOT NULL,
    undo_for TEXT,
    intent TEXT NOT NULL,
    authorized_at INTEGER NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('prepared', 'verified', 'unchanged', 'manual'))
) STRICT;
CREATE UNIQUE INDEX active_target ON operations(requester, target)
    WHERE status IN ('prepared', 'manual');
CREATE UNIQUE INDEX verified_undo ON operations(undo_for)
    WHERE undo_for IS NOT NULL AND status = 'verified';
CREATE TABLE readbacks (
    sequence INTEGER PRIMARY KEY,
    operation_id TEXT NOT NULL REFERENCES operations(id),
    observed_at INTEGER NOT NULL,
    observed TEXT,
    native_success INTEGER CHECK (native_success IN (0, 1)),
    status TEXT NOT NULL CHECK (status IN ('verified', 'unchanged', 'manual'))
) STRICT;
PRAGMA user_version=1;";

pub(super) struct Journal {
    db: Connection,
    _lease: File,
}

pub(super) fn status(owner: &str) -> Result<&'static str, Error> {
    let Some(db) = read_only(owner)? else {
        return Ok("absent");
    };
    Ok(if needs_reconciliation(&db, owner)? {
        "reconciliation_required"
    } else {
        "ready"
    })
}

pub(super) fn read_only(owner: &str) -> Result<Option<Connection>, Error> {
    let Some(directory) = super::private::existing_directory(owner)? else {
        return Ok(None);
    };
    let path = directory.join("recovery.sqlite3");
    verify_db_files(&path, owner)?;
    open_read_only(&path)
}

fn open_read_only(path: &Path) -> Result<Option<Connection>, Error> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(200))?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != 1 {
        return Err(Error::InvalidJournal);
    }
    Ok(Some(db))
}

pub(super) fn needs_reconciliation(db: &Connection, owner: &str) -> Result<bool, Error> {
    Ok(db.query_row(
        "SELECT EXISTS (SELECT 1 FROM operations WHERE requester=?1
         AND status IN ('prepared', 'manual'))",
        [owner],
        |row| row.get(0),
    )?)
}

pub(super) fn latest_undo(
    db: &Connection,
    owner: &str,
    live: &TaskState,
) -> Result<Option<String>, Error> {
    if live.enabled {
        return Ok(None);
    }
    let last: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT o.id, o.undo_for FROM operations o
             JOIN readbacks r ON r.operation_id=o.id AND r.status='verified'
             WHERE o.requester=?1 AND o.target=?2 AND o.status='verified'
             ORDER BY r.sequence DESC LIMIT 1",
            params![owner, live.identity.path],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((id, None)) = last else {
        return Ok(None);
    };
    Ok((undo_source(db, &id, owner)? == *live).then_some(id))
}

pub(super) fn new_id(db: &Connection) -> Result<String, Error> {
    Ok(db.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?)
}

fn verify_db_files(path: &Path, owner: &str) -> Result<(), Error> {
    for suffix in ["sqlite3-journal", "sqlite3-wal", "sqlite3-shm"] {
        super::private::verify_file(&path.with_extension(suffix), owner)?;
    }
    super::private::verify_file(path, owner)?;
    Ok(())
}

impl Journal {
    pub(super) fn open(directory: &Path, owner: &str) -> Result<Self, Error> {
        let lock = directory.join("operation.lock");
        let path = directory.join("recovery.sqlite3");
        super::private::verify_file(&lock, owner)?;
        let lease = Self::lock(&lock)?;
        verify_db_files(&path, owner)?;
        super::private::verify_file(&lock, owner)?;
        Self::open_with_lease(&path, lease)
    }

    #[cfg(test)]
    pub(super) fn open_fixture(directory: &Path) -> Result<Self, Error> {
        let lease = Self::lock(&directory.join("operation.lock"))?;
        Self::open_with_lease(&directory.join("recovery.sqlite3"), lease)
    }

    #[cfg(test)]
    pub(super) fn read_only_fixture(directory: &Path) -> Result<Option<Connection>, Error> {
        open_read_only(&directory.join("recovery.sqlite3"))
    }

    fn lock(path: &Path) -> Result<File, Error> {
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        match lease.try_lock() {
            Ok(()) => Ok(lease),
            Err(TryLockError::WouldBlock) => Err(Error::Busy),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn open_with_lease(path: &Path, lease: File) -> Result<Self, Error> {
        let mut db = Connection::open_with_flags(
            path,
            OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_millis(200))?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA synchronous=EXTRA; PRAGMA foreign_keys=ON;",
        )?;
        let mode: String = db.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        if mode != "delete" {
            return Err(Error::InvalidJournal);
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        match version {
            0 => tx.execute_batch(SCHEMA)?,
            1 => (),
            _ => return Err(Error::InvalidJournal),
        }
        let extra_objects: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type IN ('trigger', 'view'))",
            [],
            |row| row.get(0),
        )?;
        if extra_objects {
            return Err(Error::InvalidJournal);
        }
        tx.commit()?;
        db.execute_batch("PRAGMA max_page_count=4096;")?;
        Ok(Self { db, _lease: lease })
    }

    pub(super) fn new_id(&self) -> Result<String, Error> {
        new_id(&self.db)
    }

    pub(super) fn save_plan(&self, intent: &Intent) -> Result<(), Error> {
        self.db.execute(
            "INSERT INTO plans VALUES (?1, ?2, 0)",
            params![intent.id, serde_json::to_string(intent)?],
        )?;
        Ok(())
    }

    pub(super) fn plan(&self, id: &str) -> Result<Intent, Error> {
        let proposal: String = self
            .db
            .query_row(
                "SELECT proposal FROM plans WHERE id=?1 AND consumed=0",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Error::Missing)?;
        let intent: Intent = serde_json::from_str(&proposal)?;
        if intent.id != id || intent.undo_for.is_some() || !intent.is_well_formed() {
            return Err(Error::InvalidJournal);
        }
        Ok(intent)
    }

    pub(super) fn undo_source(&self, id: &str, requester: &str) -> Result<TaskState, Error> {
        undo_source(&self.db, id, requester)
    }

    pub(super) fn latest_undo(
        &self,
        owner: &str,
        live: &TaskState,
    ) -> Result<Option<String>, Error> {
        latest_undo(&self.db, owner, live)
    }
}

fn undo_source(db: &Connection, id: &str, requester: &str) -> Result<TaskState, Error> {
    let (serialized, readback): (String, String) = db
        .query_row(
            "SELECT o.intent, r.observed FROM operations o
                 JOIN readbacks r ON r.operation_id=o.id AND r.status='verified'
                 WHERE o.id=?1 AND o.requester=?2 AND o.status='verified' AND o.undo_for IS NULL
                 AND NOT EXISTS (SELECT 1 FROM operations WHERE undo_for=o.id AND status='verified')
                 ORDER BY r.sequence DESC LIMIT 1",
            params![id, requester],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(Error::Missing)?;
    let intent: Intent = serde_json::from_str(&serialized)?;
    let observed = serde_json::from_str(&readback)?;
    if intent.id != id
        || intent.requester != requester
        || intent.undo_for.is_some()
        || intent.reconcile(Some(&observed)) != Readback::Verified
    {
        return Err(Error::InvalidJournal);
    }
    Ok(observed)
}

impl Journal {
    pub(super) fn check_available(&self, intent: &Intent) -> Result<(), Error> {
        let active: bool = self.db.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM operations
                WHERE requester=?1 AND target=?2 AND status IN ('prepared', 'manual')
            )",
            params![intent.requester, intent.before.identity.path],
            |row| row.get(0),
        )?;
        if active {
            return Err(Error::Pending);
        }
        Ok(())
    }

    pub(super) fn prepare(&mut self, intent: &Intent, authorized_at: i64) -> Result<(), Error> {
        self.check_available(intent)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let serialized = serde_json::to_string(intent)?;
        if intent.undo_for.is_none()
            && tx.execute(
                "UPDATE plans SET consumed=1 WHERE id=?1 AND proposal=?2 AND consumed=0",
                params![intent.id, serialized],
            )? != 1
        {
            return Err(Error::Missing);
        }

        tx.execute(
            "INSERT INTO operations VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'prepared')",
            params![
                intent.id,
                intent.requester,
                intent.before.identity.path,
                intent.undo_for,
                serialized,
                authorized_at
            ],
        )?;
        // SQLite's EXTRA settings flush the prepare before the native call.
        tx.commit()?;
        let durable: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM operations
             WHERE id=?1 AND requester=?2 AND target=?3 AND intent=?4
             AND authorized_at=?5 AND status='prepared')",
            params![
                intent.id,
                intent.requester,
                intent.before.identity.path,
                serialized,
                authorized_at
            ],
            |row| row.get(0),
        )?;
        if !durable {
            return Err(Error::InvalidJournal);
        }
        Ok(())
    }

    pub(super) fn unresolved(
        &self,
        requester: &str,
        id: Option<&str>,
    ) -> Result<Vec<Intent>, Error> {
        let mut stmt = self.db.prepare(
            "SELECT id, intent FROM operations
             WHERE requester=?1 AND (?2 IS NULL OR id=?2) AND status IN ('prepared', 'manual')
             ORDER BY authorized_at, id",
        )?;
        let mut intents = Vec::new();
        let mut rows = stmt.query(params![requester, id])?;
        while let Some(row) = rows.next()? {
            let stored_id: String = row.get(0)?;
            let serialized: String = row.get(1)?;
            let intent: Intent = serde_json::from_str(&serialized)?;
            if intent.id != stored_id || intent.requester != requester || !intent.is_well_formed() {
                return Err(Error::InvalidJournal);
            }
            intents.push(intent);
        }
        Ok(intents)
    }

    pub(super) fn readback(
        &mut self,
        intent: &Intent,
        observed: Option<&TaskState>,
        at: i64,
        native_success: Option<bool>,
    ) -> Result<Readback, Error> {
        let result = intent.reconcile(observed);
        let status = match result {
            Readback::Verified => "verified",
            Readback::Unchanged => "unchanged",
            Readback::ManualRecovery => "manual",
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute(
            "UPDATE operations SET status=?2 WHERE id=?1 AND status IN ('prepared', 'manual')",
            params![intent.id, status],
        )? != 1
        {
            return Err(Error::Missing);
        }
        tx.execute(
            "INSERT INTO readbacks(operation_id, observed_at, observed, native_success, status)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                intent.id,
                at,
                observed.map(serde_json::to_string).transpose()?,
                native_success,
                status
            ],
        )?;
        tx.commit()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unfalter_core::recovery::TaskIdentity;

    #[test]
    fn durable_prepare_survives_reopen_and_prevents_replay() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.sqlite3");
        let open = || Journal::open_with_lease(&db, tempfile::tempfile().unwrap()).unwrap();
        let mut journal = open();
        let before = task("definition".into());
        let intent = Intent::new(journal.new_id().unwrap(), before.clone(), None, 100).unwrap();
        journal.save_plan(&intent).unwrap();
        journal.prepare(&intent, 101).unwrap();
        assert!(matches!(journal.plan(&intent.id), Err(Error::Missing)));
        assert!(matches!(
            journal.check_available(&intent),
            Err(Error::Pending)
        ));
        drop(journal);

        let mut journal = open();
        let pending = journal.unresolved("owner", None).unwrap();
        assert_eq!(pending, std::slice::from_ref(&intent));
        let mut after = before;
        after.enabled = false;
        assert_eq!(
            journal.readback(&intent, Some(&after), 200, None).unwrap(),
            Readback::Verified
        );
        assert_eq!(journal.undo_source(&intent.id, "owner").unwrap(), after);
        assert!(journal.unresolved("owner", None).unwrap().is_empty());
    }

    #[test]
    fn only_the_latest_matching_verified_disable_is_eligible_for_desktop_undo() {
        let directory = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_fixture(directory.path()).unwrap();
        let before = task("original definition".into());
        let mut after = before.clone();
        after.enabled = false;

        // A second disable can follow an external re-enable. Journal sequence, not clock,
        // identifies its receipt as the newest.
        let mut newest = String::new();
        for timestamp in [200, 100] {
            let intent =
                Intent::new(journal.new_id().unwrap(), before.clone(), None, timestamp).unwrap();
            journal.save_plan(&intent).unwrap();
            journal.prepare(&intent, timestamp).unwrap();
            assert_eq!(
                journal
                    .readback(&intent, Some(&after), timestamp, None)
                    .unwrap(),
                Readback::Verified
            );
            newest = intent.id;
        }
        assert_eq!(
            journal.latest_undo("owner", &after).unwrap(),
            Some(newest.clone())
        );

        let mut changed = after.clone();
        changed.identity.definition = "replacement".into();
        assert_eq!(journal.latest_undo("owner", &changed).unwrap(), None);

        let undo =
            Intent::new(journal.new_id().unwrap(), after.clone(), Some(newest), 300).unwrap();
        journal.prepare(&undo, 300).unwrap();
        journal.readback(&undo, Some(&before), 300, None).unwrap();
        assert_eq!(journal.latest_undo("owner", &after).unwrap(), None);
    }

    #[test]
    fn disk_full_prepare_rolls_back_the_plan_consumption() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.sqlite3");
        let mut journal = Journal::open_with_lease(&db, tempfile::tempfile().unwrap()).unwrap();
        let intent = Intent::new(
            journal.new_id().unwrap(),
            task("x".repeat(28_000)),
            None,
            100,
        )
        .unwrap();
        journal.save_plan(&intent).unwrap();
        let pages: i64 = journal
            .db
            .query_row("PRAGMA page_count", [], |row| row.get(0))
            .unwrap();
        journal
            .db
            .pragma_update(None, "max_page_count", pages)
            .unwrap();
        assert!(matches!(
            journal.prepare(&intent, 101),
            Err(Error::Sql(error))
                if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull)
        ));
        assert_eq!(journal.plan(&intent.id).unwrap(), intent);
        assert!(journal.unresolved("owner", None).unwrap().is_empty());
    }

    fn task(definition: String) -> TaskState {
        TaskState {
            identity: TaskIdentity {
                owner: "owner".into(),
                path: "\\Fixture".into(),
                definition,
                access: "access".into(),
            },
            enabled: true,
        }
    }
}
