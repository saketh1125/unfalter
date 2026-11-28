use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use unfalter_core::baseline::{
    BaselineAssessment, BaselineKey, BaselineMaturity, FrozenReference, IneligibilityReason,
    MAX_CONTEXT_RUNS, MetricKind, RecordedSession, SessionContext, SessionOutcome, SessionRole,
    SessionStats, TemperatureReading, ThermalCoverage, assess_baseline,
    evaluate_context_eligibility, median_of_slice,
};
use unfalter_core::{CheckData, Observation, Quality};

use crate::platform::state;

const DATABASE: &str = "history.sqlite3";
const APPLICATION_ID: i32 = 0x554E_464C; // UNFL
const SCHEMA_VERSION_V1: u32 = 1;
const SCHEMA_VERSION: u32 = 2;
const RETAIN_SECONDS: i64 = 48 * 60 * 60;
const BUSY_TIMEOUT: Duration = Duration::from_millis(250);
// Reserve room for a full-database WAL transaction within the combined 100 MiB budget.
const MAX_DATABASE_BYTES: u32 = 48 * 1024 * 1024;
const WAL_CHECKPOINT_BYTES: u64 = 1024 * 1024;

const SCHEMA_V1: &str = "
    CREATE TABLE runs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        sampled_at_utc TEXT NOT NULL,
        sampled_at_unix INTEGER NOT NULL
    );
    CREATE INDEX runs_sampled_at ON runs(sampled_at_unix);
    CREATE TABLE observations (
        run_id INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
        ordinal INTEGER NOT NULL,
        evidence TEXT NOT NULL,
        PRIMARY KEY (run_id, ordinal)
    ) WITHOUT ROWID;
";

const SCHEMA_V1_TO_V2: &str = "
    CREATE TABLE baselines (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        baseline_key_id TEXT NOT NULL,
        baseline_key_json TEXT NOT NULL,
        reference_version INTEGER NOT NULL,
        maturity TEXT NOT NULL,
        median_ms REAL,
        scaled_mad_ms REAL,
        threshold_fraction REAL,
        reference_temp_c REAL,
        thermal_coverage TEXT NOT NULL,
        supporting_session_ids_json TEXT NOT NULL,
        supporting_dates_json TEXT NOT NULL,
        created_at_utc TEXT NOT NULL,
        validated_at_utc TEXT,
        superseded_at_utc TEXT,
        UNIQUE (baseline_key_id, reference_version)
    );
    CREATE TABLE benchmark_sessions (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        baseline_key_id TEXT NOT NULL,
        baseline_key_json TEXT NOT NULL,
        role TEXT NOT NULL,
        candidate_version INTEGER NOT NULL,
        outcome TEXT NOT NULL,
        abort_reason TEXT,
        sampled_at_utc TEXT NOT NULL,
        sampled_at_unix INTEGER NOT NULL,
        utc_date TEXT NOT NULL,
        os_version TEXT NOT NULL,
        driver_version TEXT,
        temperature_c REAL,
        temperature_quality TEXT NOT NULL,
        temperature_source TEXT NOT NULL,
        temperature_reason TEXT,
        background_cpu_busy REAL,
        repeats_json TEXT,
        median_ms REAL,
        scaled_mad_ms REAL,
        variability_ratio REAL,
        eligible_context INTEGER NOT NULL,
        counts_toward_baseline INTEGER NOT NULL,
        ineligibility_json TEXT NOT NULL
    );
    CREATE INDEX benchmark_sessions_key_time
        ON benchmark_sessions(baseline_key_id, sampled_at_unix, id);
";

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Evidence(#[from] serde_json::Error),
    #[error("another process is writing history")]
    Busy,
    #[error("no saved collection")]
    NoHistory,
    #[error("unrecognized history database")]
    Incompatible,
    #[error("the history storage budget was reached")]
    AtCapacity,
    #[error("a validated baseline already exists for this context")]
    AlreadyValidated,
    #[error("database migration backup verification failed")]
    MigrationBackupFailed,
}

#[derive(Serialize)]
pub(crate) struct SavedCheck {
    pub(crate) run_id: i64,
    pub(crate) sampled_at_utc: String,
    #[serde(flatten)]
    pub(crate) data: CheckData,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SchemaState {
    Empty,
    V1,
    Current,
}

pub(crate) struct Collector {
    path: PathBuf,
    // Keep the OS lock until the command has finished recording the collection.
    _lease: File,
}

impl Collector {
    pub(crate) fn acquire() -> Result<Self, Error> {
        let directory = state::directory()?;
        state::ensure_local(&directory)?;
        state::create_directory(&directory)?;
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("collect.lock"))?;
        match lease.try_lock() {
            Ok(()) => Ok(Self {
                path: directory.join(DATABASE),
                _lease: lease,
            }),
            Err(TryLockError::WouldBlock) => Err(Error::Busy),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    pub(crate) fn latest_sample_unix(&self) -> Result<Option<i64>, Error> {
        let Some(db) = reader(&self.path)? else {
            return Ok(None);
        };
        if matches!(schema_state(&db)?, SchemaState::Empty) {
            return Ok(None);
        }
        let last = db
            .query_row(
                "SELECT sampled_at_unix FROM runs ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(last)
    }

    pub(crate) fn save(
        &self,
        sampled_at: &str,
        unix_time: i64,
        data: &CheckData,
    ) -> Result<i64, Error> {
        let (mut db, initialize) = self.open_writable()?;
        write_run(
            &mut db,
            initialize,
            sampled_at,
            unix_time,
            &data.observations,
        )
    }

    pub(crate) fn check_calibration_ready(
        &self,
        key: &BaselineKey,
        metric_kind: MetricKind,
        recalibrate: bool,
    ) -> Result<BaselineAssessment, Error> {
        let assessment = read_baseline_assessment_at(&self.path, key, metric_kind)?;
        if assessment.active_reference.is_some()
            && assessment.active_candidate.is_none()
            && !recalibrate
        {
            return Err(Error::AlreadyValidated);
        }
        Ok(assessment)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_benchmark_session(
        &self,
        role: SessionRole,
        recalibrate: bool,
        outcome: SessionOutcome,
        abort_reason: Option<&str>,
        sampled_at_utc: &str,
        unix_time: i64,
        utc_date: &str,
        context: &SessionContext,
        stats: Option<&SessionStats>,
        metric_kind: MetricKind,
    ) -> Result<(RecordedSession, BaselineAssessment), Error> {
        let (mut db, initialize) = self.open_writable()?;
        record_session_tx(
            &mut db,
            initialize,
            role,
            recalibrate,
            outcome,
            abort_reason,
            sampled_at_utc,
            unix_time,
            utc_date,
            context,
            stats,
            metric_kind,
        )
    }

    fn open_writable(&self) -> Result<(Connection, bool), Error> {
        state::ensure_local(&self.path)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
        let mut db = open(&self.path, flags)?;
        let journal: String = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        if !journal.eq_ignore_ascii_case("wal") {
            return Err(Error::Incompatible);
        }
        db.execute_batch(
            "PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA cache_spill=OFF;",
        )?;
        prepare_budget(&db, &self.path)?;
        let initialize = match schema_state(&db)? {
            SchemaState::Empty => true,
            SchemaState::V1 => {
                migrate_v1_to_v2(&mut db, &self.path)?;
                false
            }
            SchemaState::Current => false,
        };
        Ok((db, initialize))
    }
}

pub(crate) fn latest() -> Result<SavedCheck, Error> {
    let path = state::directory()?.join(DATABASE);
    latest_at(&path)
}

pub(crate) fn latest_at(path: &Path) -> Result<SavedCheck, Error> {
    let mut db = reader(path)?.ok_or(Error::NoHistory)?;
    let snapshot = db.transaction()?;
    if matches!(schema_state(&snapshot)?, SchemaState::Empty) {
        return Err(Error::NoHistory);
    }
    let run: Option<(i64, String)> = snapshot
        .query_row(
            "SELECT id, sampled_at_utc FROM runs ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (run_id, sampled_at_utc) = run.ok_or(Error::NoHistory)?;
    let observations = {
        let mut stmt = snapshot
            .prepare("SELECT evidence FROM observations WHERE run_id=?1 ORDER BY ordinal")?;
        let rows = stmt.query_map([run_id], |row| row.get::<_, String>(0))?;
        let mut observations = Vec::new();
        for row in rows {
            observations.push(serde_json::from_str(&row?)?);
        }
        if observations.is_empty() {
            return Err(Error::Incompatible);
        }
        observations
    };
    snapshot.commit()?;
    Ok(SavedCheck {
        run_id,
        sampled_at_utc,
        data: CheckData::assess(observations),
    })
}

pub(crate) fn read_history_summary() -> Result<Option<(i64, String)>, Error> {
    let path = state::directory()?.join(DATABASE);
    let Some(db) = reader(&path)? else {
        return Ok(None);
    };
    if matches!(schema_state(&db)?, SchemaState::Empty) {
        return Ok(None);
    }
    db.query_row(
        "SELECT id, sampled_at_utc FROM runs ORDER BY id DESC LIMIT 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .map_err(Into::into)
}

pub(crate) fn read_baseline_assessment(
    key: &BaselineKey,
    metric_kind: MetricKind,
) -> Result<BaselineAssessment, Error> {
    let path = state::directory()?.join(DATABASE);
    read_baseline_assessment_at(&path, key, metric_kind)
}

pub(crate) fn read_baseline_assessment_at(
    path: &Path,
    key: &BaselineKey,
    metric_kind: MetricKind,
) -> Result<BaselineAssessment, Error> {
    let Some(mut db) = reader(path)? else {
        return Ok(assess_baseline(key, metric_kind, &[], &[]));
    };
    let tx = db.transaction()?;
    match schema_state(&tx)? {
        SchemaState::Empty | SchemaState::V1 => {
            return Ok(assess_baseline(key, metric_kind, &[], &[]));
        }
        SchemaState::Current => {}
    }
    let key_id = key.canonical_id();
    let sessions = load_sessions(&tx, &key_id)?;
    let references = load_references(&tx, &key_id)?;
    tx.commit()?;
    Ok(assess_baseline(key, metric_kind, &sessions, &references))
}

fn reader(path: &Path) -> Result<Option<Connection>, Error> {
    if file_size(path)? == 0 {
        return Ok(None);
    }
    state::ensure_local(path)?;
    let db = open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.pragma_update(None, "query_only", true)?;
    Ok(Some(db))
}

fn open(path: &Path, flags: OpenFlags) -> Result<Connection, Error> {
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(BUSY_TIMEOUT)?;
    db.pragma_update(None, "trusted_schema", false)?;
    Ok(db)
}

fn schema_state(db: &Connection) -> Result<SchemaState, Error> {
    let application: i32 = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match (application, version) {
        (APPLICATION_ID, SCHEMA_VERSION) => Ok(SchemaState::Current),
        (APPLICATION_ID, SCHEMA_VERSION_V1) => Ok(SchemaState::V1),
        (0, 0) => {
            let empty: bool = db.query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)",
                [],
                |row| row.get(0),
            )?;
            if empty {
                Ok(SchemaState::Empty)
            } else {
                Err(Error::Incompatible)
            }
        }
        _ => Err(Error::Incompatible),
    }
}

fn backup_and_verify_v1(db: &Connection, db_path: &Path) -> Result<PathBuf, Error> {
    let parent = db_path.parent().ok_or(Error::MigrationBackupFailed)?;
    let expected_runs: i64 = db.query_row("SELECT count(*) FROM runs", [], |row| row.get(0))?;
    let expected_obs: i64 =
        db.query_row("SELECT count(*) FROM observations", [], |row| row.get(0))?;

    let temp_backup = tempfile::NamedTempFile::new_in(parent)?;
    let temp_path = temp_backup.path().to_path_buf();
    {
        let mut dst = Connection::open(&temp_path)?;
        let backup = Backup::new(db, &mut dst)?;
        backup.run_to_completion(1024, Duration::from_millis(5), None)?;
    }

    // Verify the backup independently before mutating the live v1 database.
    {
        let verify = open(&temp_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let app_id: i32 = verify.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let user_ver: u32 = verify.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let integrity: String =
            verify.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
        let runs: i64 = verify.query_row("SELECT count(*) FROM runs", [], |row| row.get(0))?;
        let obs: i64 =
            verify.query_row("SELECT count(*) FROM observations", [], |row| row.get(0))?;
        if app_id != APPLICATION_ID
            || user_ver != SCHEMA_VERSION_V1
            || !integrity.eq_ignore_ascii_case("ok")
            || runs != expected_runs
            || obs != expected_obs
        {
            return Err(Error::MigrationBackupFailed);
        }
    }

    let backup_path = db_path.with_extension("v1-backup.sqlite3");
    if backup_path.exists() {
        let _ = std::fs::remove_file(&backup_path);
    }
    temp_backup.as_file().sync_all()?;
    temp_backup
        .persist_noclobber(&backup_path)
        .map_err(|failure| failure.error)?;
    Ok(backup_path)
}

fn migrate_v1_to_v2(db: &mut Connection, db_path: &Path) -> Result<PathBuf, Error> {
    let backup_path = backup_and_verify_v1(db, db_path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA_V1_TO_V2)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(backup_path)
}

fn prepare_budget(db: &Connection, path: &Path) -> Result<(), Error> {
    let page_size: u32 = db.pragma_query_value(None, "page_size", |row| row.get(0))?;
    let max_pages = MAX_DATABASE_BYTES / page_size;
    let page_count: u32 = db.pragma_query_value(None, "page_count", |row| row.get(0))?;
    if page_count > max_pages {
        return Err(Error::AtCapacity);
    }
    db.pragma_update(None, "max_page_count", max_pages)?;

    if file_size(&path.with_extension("sqlite3-wal"))? >= WAL_CHECKPOINT_BYTES {
        let busy: bool = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        if busy {
            return Err(Error::Busy);
        }
    }
    Ok(())
}

fn file_size(path: &Path) -> io::Result<u64> {
    match path.metadata() {
        Ok(metadata) => Ok(metadata.len()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

fn initialize_v2_schema(tx: &rusqlite::Transaction<'_>) -> Result<(), Error> {
    tx.execute_batch(SCHEMA_V1)?;
    tx.execute_batch(SCHEMA_V1_TO_V2)?;
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

fn write_run(
    db: &mut Connection,
    initialize: bool,
    sampled_at: &str,
    unix_time: i64,
    observations: &[Observation],
) -> Result<i64, Error> {
    let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if initialize {
        initialize_v2_schema(&transaction)?;
    }
    transaction.execute(
        "DELETE FROM runs WHERE sampled_at_unix < ?1",
        [unix_time.saturating_sub(RETAIN_SECONDS)],
    )?;
    transaction.execute(
        "INSERT INTO runs(sampled_at_utc, sampled_at_unix) VALUES (?1, ?2)",
        params![sampled_at, unix_time],
    )?;
    let run_id = transaction.last_insert_rowid();
    {
        let mut insert = transaction
            .prepare("INSERT INTO observations(run_id, ordinal, evidence) VALUES (?1, ?2, ?3)")?;
        for (ordinal, observation) in observations.iter().enumerate() {
            insert.execute(params![
                run_id,
                ordinal as i64,
                serde_json::to_string(observation)?
            ])?;
        }
    }
    transaction.commit()?;
    Ok(run_id)
}

#[allow(clippy::too_many_arguments)]
fn record_session_tx(
    db: &mut Connection,
    initialize: bool,
    role: SessionRole,
    recalibrate: bool,
    outcome: SessionOutcome,
    abort_reason: Option<&str>,
    sampled_at_utc: &str,
    unix_time: i64,
    utc_date: &str,
    context: &SessionContext,
    stats: Option<&SessionStats>,
    metric_kind: MetricKind,
) -> Result<(RecordedSession, BaselineAssessment), Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if initialize {
        initialize_v2_schema(&tx)?;
    }
    let key_id = context.key.canonical_id();
    let key_json = serde_json::to_string(&context.key)?;
    let mut existing_sessions = load_sessions(&tx, &key_id)?;
    let existing_refs = load_references(&tx, &key_id)?;
    let pre = assess_baseline(
        &context.key,
        metric_kind,
        &existing_sessions,
        &existing_refs,
    );

    let candidate_version = match role {
        SessionRole::Calibration => {
            if let Some(candidate) = &pre.active_candidate {
                candidate.candidate_version
            } else if let Some(active) = &pre.active_reference {
                if recalibrate {
                    active.reference_version + 1
                } else {
                    return Err(Error::AlreadyValidated);
                }
            } else {
                pre.superseded_versions
                    .iter()
                    .copied()
                    .max()
                    .map_or(1, |v| v + 1)
            }
        }
        SessionRole::Evaluation => pre
            .active_reference
            .as_ref()
            .map_or(0, |reference| reference.reference_version),
    };

    let ref_temp_c = match role {
        SessionRole::Evaluation => pre
            .active_reference
            .as_ref()
            .and_then(|reference| reference.reference_temp_c),
        SessionRole::Calibration => {
            let candidate_temps: Vec<f64> = existing_sessions
                .iter()
                .filter(|s| {
                    s.role == SessionRole::Calibration
                        && s.candidate_version == candidate_version
                        && s.eligible_context
                        && s.counts_toward_baseline
                        && s.context.temperature.quality == Quality::Valid
                })
                .filter_map(|s| s.context.temperature.value_c)
                .collect();
            median_of_slice(&candidate_temps)
        }
    };

    let repeats_len = stats.map_or(0, |s| s.repeats_ms.len());
    let mut reasons = evaluate_context_eligibility(outcome, repeats_len, context, ref_temp_c);
    let eligible_context = reasons.is_empty();

    let duplicate_date = if eligible_context {
        match role {
            SessionRole::Calibration => pre
                .active_candidate
                .as_ref()
                .is_some_and(|c| c.supporting_dates.iter().any(|d| d == utc_date)),
            SessionRole::Evaluation => pre.active_reference.as_ref().is_some_and(|reference| {
                let min_id = reference
                    .supporting_session_ids
                    .iter()
                    .copied()
                    .max()
                    .unwrap_or(0);
                existing_sessions.iter().any(|s| {
                    s.role == SessionRole::Evaluation
                        && s.session_id > min_id
                        && s.eligible_context
                        && s.counts_toward_baseline
                        && s.utc_date == utc_date
                })
            }),
        }
    } else {
        false
    };
    if duplicate_date {
        reasons.push(IneligibilityReason::DuplicateUtcDate);
    }
    let counts_toward_baseline = eligible_context
        && !duplicate_date
        && (role == SessionRole::Calibration || pre.active_reference.is_some());

    let repeats_json = stats
        .map(|s| serde_json::to_string(&s.repeats_ms))
        .transpose()?;
    let ineligibility_json = serde_json::to_string(&reasons)?;
    tx.execute(
        "INSERT INTO benchmark_sessions(
            baseline_key_id, baseline_key_json, role, candidate_version, outcome, abort_reason,
            sampled_at_utc, sampled_at_unix, utc_date, os_version, driver_version,
            temperature_c, temperature_quality, temperature_source, temperature_reason,
            background_cpu_busy, repeats_json, median_ms, scaled_mad_ms, variability_ratio,
            eligible_context, counts_toward_baseline, ineligibility_json
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15,
            ?16, ?17, ?18, ?19, ?20,
            ?21, ?22, ?23
        )",
        params![
            key_id,
            key_json,
            role_str(role),
            i64::from(candidate_version),
            outcome_str(outcome),
            abort_reason,
            sampled_at_utc,
            unix_time,
            utc_date,
            context.os_version,
            context.driver_version,
            context.temperature.value_c,
            context.temperature.quality.label(),
            context.temperature.source.as_ref(),
            context.temperature.reason.as_deref(),
            context.background_cpu_busy,
            repeats_json,
            stats.map(|s| s.median_ms),
            stats.map(|s| s.scaled_mad_ms),
            stats.map(|s| s.variability_ratio),
            i64::from(eligible_context),
            i64::from(counts_toward_baseline),
            ineligibility_json,
        ],
    )?;
    let session_id = tx.last_insert_rowid();

    let recorded = RecordedSession {
        session_id,
        role,
        outcome,
        abort_reason: abort_reason.map(str::to_string),
        candidate_version,
        sampled_at_utc: sampled_at_utc.to_string(),
        utc_date: utc_date.to_string(),
        context: context.clone(),
        stats: stats.cloned(),
        eligible_context,
        counts_toward_baseline,
        ineligibility_reasons: reasons,
    };
    existing_sessions.push(recorded.clone());

    let updated = assess_baseline(
        &context.key,
        metric_kind,
        &existing_sessions,
        &existing_refs,
    );
    sync_baselines(&tx, &key_id, &key_json, sampled_at_utc, &updated)?;
    prune_unreferenced_sessions(&tx, &key_id, &updated)?;
    tx.commit()?;
    Ok((recorded, updated))
}

fn sync_baselines(
    tx: &rusqlite::Transaction<'_>,
    key_id: &str,
    key_json: &str,
    now_utc: &str,
    assessment: &BaselineAssessment,
) -> Result<(), Error> {
    for &superseded_version in &assessment.superseded_versions {
        tx.execute(
            "UPDATE baselines
             SET maturity = 'superseded', superseded_at_utc = COALESCE(superseded_at_utc, ?1)
             WHERE baseline_key_id = ?2 AND reference_version = ?3 AND maturity != 'superseded'",
            params![now_utc, key_id, i64::from(superseded_version)],
        )?;
    }

    if let Some(reference) = &assessment.active_reference {
        let ids_json = serde_json::to_string(&reference.supporting_session_ids)?;
        let dates_json = serde_json::to_string(&reference.supporting_dates)?;
        tx.execute(
            "INSERT INTO baselines(
                baseline_key_id, baseline_key_json, reference_version, maturity,
                median_ms, scaled_mad_ms, threshold_fraction, reference_temp_c,
                thermal_coverage, supporting_session_ids_json, supporting_dates_json,
                created_at_utc, validated_at_utc, superseded_at_utc
            ) VALUES (?1, ?2, ?3, 'validated', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL)
            ON CONFLICT(baseline_key_id, reference_version) DO UPDATE SET
                maturity = 'validated',
                median_ms = excluded.median_ms,
                scaled_mad_ms = excluded.scaled_mad_ms,
                threshold_fraction = excluded.threshold_fraction,
                reference_temp_c = excluded.reference_temp_c,
                thermal_coverage = excluded.thermal_coverage,
                supporting_session_ids_json = excluded.supporting_session_ids_json,
                supporting_dates_json = excluded.supporting_dates_json,
                validated_at_utc = COALESCE(baselines.validated_at_utc, excluded.validated_at_utc)",
            params![
                key_id,
                key_json,
                i64::from(reference.reference_version),
                reference.median_ms,
                reference.scaled_mad_ms,
                reference.threshold_fraction,
                reference.reference_temp_c,
                thermal_cov_str(reference.thermal_coverage),
                ids_json,
                dates_json,
                now_utc,
                reference.validated_at_utc,
            ],
        )?;
    }

    if let Some(candidate) = &assessment.active_candidate {
        let ids_json = serde_json::to_string(&candidate.supporting_session_ids)?;
        let dates_json = serde_json::to_string(&candidate.supporting_dates)?;
        tx.execute(
            "INSERT INTO baselines(
                baseline_key_id, baseline_key_json, reference_version, maturity,
                median_ms, scaled_mad_ms, threshold_fraction, reference_temp_c,
                thermal_coverage, supporting_session_ids_json, supporting_dates_json,
                created_at_utc, validated_at_utc, superseded_at_utc
            ) VALUES (?1, ?2, ?3, 'provisional', NULL, NULL, NULL, NULL, ?4, ?5, ?6, ?7, NULL, NULL)
            ON CONFLICT(baseline_key_id, reference_version) DO UPDATE SET
                thermal_coverage = excluded.thermal_coverage,
                supporting_session_ids_json = excluded.supporting_session_ids_json,
                supporting_dates_json = excluded.supporting_dates_json",
            params![
                key_id,
                key_json,
                i64::from(candidate.candidate_version),
                thermal_cov_str(candidate.thermal_coverage),
                ids_json,
                dates_json,
                now_utc,
            ],
        )?;
    }
    Ok(())
}

/// Preserve all baseline-supporting reference sessions and up to the latest 20 comparable runs.
fn prune_unreferenced_sessions(
    tx: &rusqlite::Transaction<'_>,
    key_id: &str,
    assessment: &BaselineAssessment,
) -> Result<(), Error> {
    let mut protected: Vec<i64> = Vec::new();
    let mut stmt =
        tx.prepare("SELECT supporting_session_ids_json FROM baselines WHERE baseline_key_id = ?1")?;
    let rows = stmt.query_map([key_id], |row| row.get::<_, String>(0))?;
    for row in rows {
        let ids: Vec<i64> = serde_json::from_str(&row?)?;
        protected.extend(ids);
    }
    drop(stmt);
    if let Some(candidate) = &assessment.active_candidate {
        protected.extend(&candidate.supporting_session_ids);
    }

    let mut eval_stmt = tx.prepare(
        "SELECT id FROM benchmark_sessions
         WHERE baseline_key_id = ?1
         ORDER BY id DESC",
    )?;
    let all_ids: Vec<i64> = eval_stmt
        .query_map([key_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    drop(eval_stmt);

    let mut kept_unprotected = 0usize;
    for id in all_ids {
        if protected.contains(&id) {
            continue;
        }
        kept_unprotected += 1;
        if kept_unprotected > MAX_CONTEXT_RUNS {
            tx.execute("DELETE FROM benchmark_sessions WHERE id = ?1", [id])?;
        }
    }
    Ok(())
}

fn load_sessions(
    tx: &rusqlite::Transaction<'_>,
    key_id: &str,
) -> Result<Vec<RecordedSession>, Error> {
    let mut stmt = tx.prepare(
        "SELECT
            id, baseline_key_json, role, candidate_version, outcome, abort_reason,
            sampled_at_utc, utc_date, os_version, driver_version,
            temperature_c, temperature_quality, temperature_source, temperature_reason,
            background_cpu_busy, repeats_json, median_ms, scaled_mad_ms, variability_ratio,
            eligible_context, counts_toward_baseline, ineligibility_json
         FROM benchmark_sessions
         WHERE baseline_key_id = ?1
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([key_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, String>(7)?,
            row.get::<_, String>(8)?,
            row.get::<_, Option<String>>(9)?,
            row.get::<_, Option<f64>>(10)?,
            row.get::<_, String>(11)?,
            row.get::<_, String>(12)?,
            row.get::<_, Option<String>>(13)?,
            row.get::<_, Option<f64>>(14)?,
            row.get::<_, Option<String>>(15)?,
            row.get::<_, Option<f64>>(16)?,
            row.get::<_, Option<f64>>(17)?,
            row.get::<_, Option<f64>>(18)?,
            row.get::<_, i64>(19)?,
            row.get::<_, i64>(20)?,
            row.get::<_, String>(21)?,
        ))
    })?;
    let mut sessions = Vec::new();
    for row in rows {
        let (
            session_id,
            key_json,
            role_raw,
            candidate_version,
            outcome_raw,
            abort_reason,
            sampled_at_utc,
            utc_date,
            os_version,
            driver_version,
            temp_c,
            temp_quality_raw,
            temp_source,
            temp_reason,
            background_cpu_busy,
            repeats_json,
            median_ms,
            scaled_mad_ms,
            variability_ratio,
            eligible_int,
            counts_int,
            inelig_json,
        ) = row?;
        let key: BaselineKey = serde_json::from_str(&key_json)?;
        let role = parse_role(&role_raw)?;
        let outcome = parse_outcome(&outcome_raw)?;
        let temp_quality = parse_quality(&temp_quality_raw)?;
        let temperature = TemperatureReading {
            value_c: temp_c,
            quality: temp_quality,
            capability: temp_quality.into(),
            source: temp_source.into(),
            reason: temp_reason.map(Into::into),
        };
        let stats = match (repeats_json, median_ms, scaled_mad_ms, variability_ratio) {
            (Some(rep_json), Some(med), Some(mad), Some(var)) => {
                let repeats_ms: Vec<f64> = serde_json::from_str(&rep_json)?;
                let min_ms = repeats_ms.iter().copied().fold(f64::INFINITY, f64::min);
                let max_ms = repeats_ms.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                Some(SessionStats {
                    repeats_ms,
                    median_ms: med,
                    scaled_mad_ms: mad,
                    variability_ratio: var,
                    min_ms,
                    max_ms,
                })
            }
            _ => None,
        };
        let ineligibility_reasons: Vec<IneligibilityReason> = serde_json::from_str(&inelig_json)?;
        sessions.push(RecordedSession {
            session_id,
            role,
            outcome,
            abort_reason,
            candidate_version: candidate_version.max(0) as u32,
            sampled_at_utc,
            utc_date,
            context: SessionContext {
                key,
                os_version,
                driver_version,
                temperature,
                background_cpu_busy,
            },
            stats,
            eligible_context: eligible_int != 0,
            counts_toward_baseline: counts_int != 0,
            ineligibility_reasons,
        });
    }
    Ok(sessions)
}

fn load_references(
    tx: &rusqlite::Transaction<'_>,
    key_id: &str,
) -> Result<Vec<FrozenReference>, Error> {
    let mut stmt = tx.prepare(
        "SELECT
            baseline_key_json, reference_version, maturity,
            median_ms, scaled_mad_ms, threshold_fraction, reference_temp_c,
            thermal_coverage, supporting_session_ids_json, supporting_dates_json,
            validated_at_utc, superseded_at_utc
         FROM baselines
         WHERE baseline_key_id = ?1 AND maturity IN ('validated', 'superseded')
         ORDER BY reference_version ASC",
    )?;
    let rows = stmt.query_map([key_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<f64>>(3)?,
            row.get::<_, Option<f64>>(4)?,
            row.get::<_, Option<f64>>(5)?,
            row.get::<_, Option<f64>>(6)?,
            row.get::<_, String>(7)?,
            row.get::<_, String>(8)?,
            row.get::<_, String>(9)?,
            row.get::<_, Option<String>>(10)?,
            row.get::<_, Option<String>>(11)?,
        ))
    })?;
    let mut references = Vec::new();
    for row in rows {
        let (
            key_json,
            ref_ver,
            maturity_raw,
            median_ms,
            scaled_mad_ms,
            threshold_fraction,
            reference_temp_c,
            cov_raw,
            ids_json,
            dates_json,
            validated_at_utc,
            superseded_at_utc,
        ) = row?;
        let (
            Some(median_ms),
            Some(scaled_mad_ms),
            Some(threshold_fraction),
            Some(validated_at_utc),
        ) = (
            median_ms,
            scaled_mad_ms,
            threshold_fraction,
            validated_at_utc,
        )
        else {
            return Err(Error::Incompatible);
        };
        let key: BaselineKey = serde_json::from_str(&key_json)?;
        let maturity = match maturity_raw.as_str() {
            "validated" => BaselineMaturity::Validated,
            "superseded" => BaselineMaturity::Superseded,
            _ => return Err(Error::Incompatible),
        };
        let thermal_coverage = match cov_raw.as_str() {
            "full" => ThermalCoverage::Full,
            "partial" => ThermalCoverage::Partial,
            "unknown" => ThermalCoverage::Unknown,
            _ => return Err(Error::Incompatible),
        };
        references.push(FrozenReference {
            reference_version: ref_ver.max(0) as u32,
            key,
            maturity,
            median_ms,
            scaled_mad_ms,
            threshold_fraction,
            reference_temp_c,
            thermal_coverage,
            supporting_session_ids: serde_json::from_str(&ids_json)?,
            supporting_dates: serde_json::from_str(&dates_json)?,
            validated_at_utc,
            superseded_at_utc,
        });
    }
    Ok(references)
}

fn role_str(role: SessionRole) -> &'static str {
    match role {
        SessionRole::Calibration => "calibration",
        SessionRole::Evaluation => "evaluation",
    }
}

fn parse_role(value: &str) -> Result<SessionRole, Error> {
    match value {
        "calibration" => Ok(SessionRole::Calibration),
        "evaluation" => Ok(SessionRole::Evaluation),
        _ => Err(Error::Incompatible),
    }
}

fn outcome_str(outcome: SessionOutcome) -> &'static str {
    match outcome {
        SessionOutcome::Completed => "completed",
        SessionOutcome::Aborted => "aborted",
    }
}

fn parse_outcome(value: &str) -> Result<SessionOutcome, Error> {
    match value {
        "completed" => Ok(SessionOutcome::Completed),
        "aborted" => Ok(SessionOutcome::Aborted),
        _ => Err(Error::Incompatible),
    }
}

fn parse_quality(value: &str) -> Result<Quality, Error> {
    match value {
        "VALID" => Ok(Quality::Valid),
        "ABSENT" => Ok(Quality::Absent),
        "DENIED" => Ok(Quality::Denied),
        "INVALID" => Ok(Quality::Invalid),
        "UNAVAILABLE" => Ok(Quality::Unavailable),
        "UNSUPPORTED" => Ok(Quality::Unsupported),
        _ => Err(Error::Incompatible),
    }
}

fn thermal_cov_str(cov: ThermalCoverage) -> &'static str {
    match cov {
        ThermalCoverage::Full => "full",
        ThermalCoverage::Partial => "partial",
        ThermalCoverage::Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::ErrorCode;
    use unfalter_core::VolumeReading;
    use unfalter_core::baseline::{
        CacheMode, PowerState, QUICK_CPU_CONFIG_ID, QUICK_CPU_WORKLOAD_ID,
        QUICK_CPU_WORKLOAD_VERSION, compute_session_stats,
    };

    const TIME: &str = "2026-11-28T00:00:00Z";

    fn reading() -> Observation {
        Observation::volume(
            Ok(VolumeReading {
                available_bytes: 5,
                capacity_bytes: 100,
            }),
            "fixture.volume",
            TIME.into(),
        )
    }

    fn row_ids(db: &Connection, query: &str) -> Vec<i64> {
        db.prepare(query)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn sample_context(power: PowerState) -> SessionContext {
        SessionContext {
            key: BaselineKey {
                hardware_epoch: "x86_64:8:test-cpu".into(),
                workload_id: QUICK_CPU_WORKLOAD_ID.into(),
                workload_version: QUICK_CPU_WORKLOAD_VERSION,
                config_id: QUICK_CPU_CONFIG_ID.into(),
                os_family: "windows".into(),
                power_source: power,
                profile: "balanced".into(),
                cache_mode: CacheMode::NotApplicable,
            },
            os_version: "Windows 11 build 26200".into(),
            driver_version: None,
            temperature: TemperatureReading::missing(
                Quality::Unsupported,
                "windows.thermal",
                "no_unprivileged_thermal_source",
            ),
            background_cpu_busy: Some(0.04),
        }
    }

    #[test]
    fn successful_collection_prunes_expired_runs_and_evidence() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let first = write_run(&mut db, true, TIME, 0, &[reading()]).unwrap();
        let edge = write_run(&mut db, false, TIME, 1, &[reading()]).unwrap();
        let latest = write_run(&mut db, false, TIME, RETAIN_SECONDS + 1, &[reading()]).unwrap();

        assert!(first < edge && edge < latest);
        assert_eq!(
            row_ids(&db, "SELECT id FROM runs ORDER BY id"),
            [edge, latest]
        );
        assert_eq!(
            row_ids(&db, "SELECT run_id FROM observations ORDER BY run_id"),
            [edge, latest]
        );
    }

    #[test]
    fn full_database_keeps_the_existing_run_and_rolls_back_retention() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA page_size=512; PRAGMA foreign_keys=ON;")
            .unwrap();
        let first = write_run(&mut db, true, TIME, 0, &[reading()]).unwrap();
        let pages: u32 = db
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .unwrap();
        db.pragma_update(None, "max_page_count", pages).unwrap();
        let mut oversized = reading();
        oversized.reason = Some("x".repeat(8192).into());

        let error = write_run(
            &mut db,
            false,
            TIME,
            RETAIN_SECONDS + 1,
            &[reading(), oversized],
        )
        .unwrap_err();
        assert!(
            matches!(error, Error::Sql(error) if error.sqlite_error_code() == Some(ErrorCode::DiskFull))
        );
        assert_eq!(row_ids(&db, "SELECT id FROM runs"), [first]);
        assert_eq!(row_ids(&db, "SELECT run_id FROM observations"), [first]);
    }

    #[test]
    fn existing_unfalter_schema_is_required_for_a_nonempty_database() {
        let db = Connection::open_in_memory().unwrap();
        assert!(matches!(schema_state(&db).unwrap(), SchemaState::Empty));
        db.execute_batch("CREATE TABLE something_else (value TEXT);")
            .unwrap();
        assert!(matches!(schema_state(&db), Err(Error::Incompatible)));
    }

    #[test]
    fn blocked_checkpoint_pauses_writes_until_the_reader_closes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(DATABASE);
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE samples (reading BLOB); INSERT INTO samples VALUES (X'00');",
            )
            .unwrap();
        let mut reader =
            Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let snapshot = reader.transaction().unwrap();
        let _: i64 = snapshot
            .query_row("SELECT count(*) FROM samples", [], |row| row.get(0))
            .unwrap();
        writer
            .execute(
                "INSERT INTO samples VALUES (zeroblob(?1))",
                [WAL_CHECKPOINT_BYTES as i64 + 4096],
            )
            .unwrap();
        writer.busy_timeout(Duration::ZERO).unwrap();

        assert!(matches!(prepare_budget(&writer, &path), Err(Error::Busy)));
        snapshot.commit().unwrap();
        prepare_budget(&writer, &path).unwrap();
        assert_eq!(file_size(&path.with_extension("sqlite3-wal")).unwrap(), 0);
    }

    #[test]
    fn migrates_v1_database_with_verified_backup_and_preserves_existing_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(DATABASE);
        {
            let mut db = Connection::open(&path).unwrap();
            db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
                .unwrap();
            let tx = db.transaction().unwrap();
            tx.execute_batch(SCHEMA_V1).unwrap();
            tx.pragma_update(None, "application_id", APPLICATION_ID)
                .unwrap();
            tx.pragma_update(None, "user_version", SCHEMA_VERSION_V1)
                .unwrap();
            tx.execute(
                "INSERT INTO runs(sampled_at_utc, sampled_at_unix) VALUES (?1, ?2)",
                params![TIME, 1_700_000_000i64],
            )
            .unwrap();
            let run_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO observations(run_id, ordinal, evidence) VALUES (?1, 0, ?2)",
                params![run_id, serde_json::to_string(&reading()).unwrap()],
            )
            .unwrap();
            tx.commit().unwrap();
        }

        // Read-only access works on v1 without mutating or migrating it.
        let pre_export = latest_at(&path).unwrap();
        assert_eq!(pre_export.sampled_at_utc, TIME);
        assert!(!path.with_extension("v1-backup.sqlite3").exists());

        // Migrate v1 -> v2 and record a calibration session.
        let mut db = Connection::open(&path).unwrap();
        let backup_path = migrate_v1_to_v2(&mut db, &path).unwrap();
        assert!(backup_path.exists());
        let backup = open(&backup_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let backup_ver: u32 = backup
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(backup_ver, 1);

        let ctx = sample_context(PowerState::Ac);
        let stats = compute_session_stats(&[100.0; 5]).unwrap();
        let (session, assessment) = record_session_tx(
            &mut db,
            false,
            SessionRole::Calibration,
            false,
            SessionOutcome::Completed,
            None,
            "2026-11-28T10:00:00Z",
            1_700_000_100,
            "2026-11-28",
            &ctx,
            Some(&stats),
            MetricKind::Latency,
        )
        .unwrap();
        assert_eq!(assessment.maturity, BaselineMaturity::Provisional);
        assert!(session.eligible_context);

        // Existing snapshot still exports cleanly after migration.
        let post_export = latest_at(&path).unwrap();
        assert_eq!(post_export.run_id, pre_export.run_id);
        assert_eq!(post_export.sampled_at_utc, pre_export.sampled_at_utc);
        assert_eq!(post_export.data.observations.len(), 1);
    }

    #[test]
    fn aborted_or_unavailable_context_sessions_never_advance_maturity() {
        let mut db = Connection::open_in_memory().unwrap();
        let valid_ctx = sample_context(PowerState::Ac);
        let unknown_power_ctx = sample_context(PowerState::Unknown);
        let stats = compute_session_stats(&[100.0; 5]).unwrap();

        let (aborted, a1) = record_session_tx(
            &mut db,
            true,
            SessionRole::Calibration,
            false,
            SessionOutcome::Aborted,
            Some("cancelled"),
            "2026-11-28T10:00:00Z",
            100,
            "2026-11-28",
            &valid_ctx,
            None,
            MetricKind::Latency,
        )
        .unwrap();
        assert!(!aborted.eligible_context);
        assert_eq!(a1.maturity, BaselineMaturity::Uncalibrated);

        let (ineligible, a2) = record_session_tx(
            &mut db,
            false,
            SessionRole::Calibration,
            false,
            SessionOutcome::Completed,
            None,
            "2026-11-29T10:00:00Z",
            200,
            "2026-11-29",
            &unknown_power_ctx,
            Some(&stats),
            MetricKind::Latency,
        )
        .unwrap();
        assert!(!ineligible.eligible_context);
        assert!(
            ineligible
                .ineligibility_reasons
                .contains(&IneligibilityReason::UnavailablePowerSource)
        );
        assert_eq!(a2.maturity, BaselineMaturity::Uncalibrated);
    }

    #[test]
    fn recalibration_keeps_active_reference_until_replacement_validates() {
        let mut db = Connection::open_in_memory().unwrap();
        let ctx = sample_context(PowerState::Ac);
        let base_stats = compute_session_stats(&[100.0; 5]).unwrap();
        for (i, date) in ["2026-11-01", "2026-11-02", "2026-11-03"]
            .iter()
            .enumerate()
        {
            let (_, assessment) = record_session_tx(
                &mut db,
                i == 0,
                SessionRole::Calibration,
                false,
                SessionOutcome::Completed,
                None,
                &format!("{date}T10:00:00Z"),
                100 + i as i64 * 86_400,
                date,
                &ctx,
                Some(&base_stats),
                MetricKind::Latency,
            )
            .unwrap();
            if i < 2 {
                assert_eq!(assessment.maturity, BaselineMaturity::Provisional);
            } else {
                assert_eq!(assessment.maturity, BaselineMaturity::Validated);
                assert_eq!(
                    assessment
                        .active_reference
                        .as_ref()
                        .unwrap()
                        .reference_version,
                    1
                );
            }
        }

        // Calling calibrate without --recalibrate fails precondition.
        let err = record_session_tx(
            &mut db,
            false,
            SessionRole::Calibration,
            false,
            SessionOutcome::Completed,
            None,
            "2026-11-04T10:00:00Z",
            500_000,
            "2026-11-04",
            &ctx,
            Some(&base_stats),
            MetricKind::Latency,
        )
        .unwrap_err();
        assert!(matches!(err, Error::AlreadyValidated));

        // Explicit --recalibrate starts v2 while keeping v1 active until v2 reaches 3 dates.
        let new_stats = compute_session_stats(&[90.0; 5]).unwrap();
        for (i, date) in ["2026-11-05", "2026-11-06"].iter().enumerate() {
            let (_, assessment) = record_session_tx(
                &mut db,
                false,
                SessionRole::Calibration,
                i == 0,
                SessionOutcome::Completed,
                None,
                &format!("{date}T10:00:00Z"),
                600_000 + i as i64 * 86_400,
                date,
                &ctx,
                Some(&new_stats),
                MetricKind::Latency,
            )
            .unwrap();
            assert_eq!(
                assessment
                    .active_reference
                    .as_ref()
                    .unwrap()
                    .reference_version,
                1
            );
            assert_eq!(
                assessment
                    .active_candidate
                    .as_ref()
                    .unwrap()
                    .candidate_version,
                2
            );
        }

        let (_, promoted) = record_session_tx(
            &mut db,
            false,
            SessionRole::Calibration,
            false,
            SessionOutcome::Completed,
            None,
            "2026-11-07T10:00:00Z",
            800_000,
            "2026-11-07",
            &ctx,
            Some(&new_stats),
            MetricKind::Latency,
        )
        .unwrap();
        assert_eq!(
            promoted
                .active_reference
                .as_ref()
                .unwrap()
                .reference_version,
            2
        );
        assert!(promoted.active_candidate.is_none());
        assert_eq!(promoted.superseded_versions, vec![1]);
    }

    #[test]
    fn cpu_regression_gate_passes_three_clean_and_three_degraded_sqlite_trials() {
        let mut db = Connection::open_in_memory().unwrap();
        let ctx = sample_context(PowerState::Ac);
        let base_stats = compute_session_stats(&[100.0; 5]).unwrap();
        for (i, date) in ["2026-11-01", "2026-11-02", "2026-11-03"]
            .iter()
            .enumerate()
        {
            record_session_tx(
                &mut db,
                i == 0,
                SessionRole::Calibration,
                false,
                SessionOutcome::Completed,
                None,
                &format!("{date}T10:00:00Z"),
                100 + i as i64 * 86_400,
                date,
                &ctx,
                Some(&base_stats),
                MetricKind::Latency,
            )
            .unwrap();
        }

        // Three clean evaluation trials produce zero false positives.
        let clean_stats = compute_session_stats(&[103.0; 5]).unwrap();
        for (i, date) in ["2026-11-04", "2026-11-05", "2026-11-06"]
            .iter()
            .enumerate()
        {
            let (_, assessment) = record_session_tx(
                &mut db,
                false,
                SessionRole::Evaluation,
                false,
                SessionOutcome::Completed,
                None,
                &format!("{date}T10:00:00Z"),
                300_000 + i as i64 * 86_400,
                date,
                &ctx,
                Some(&clean_stats),
                MetricKind::Latency,
            )
            .unwrap();
            assert!(assessment.finding.is_none());
            assert_eq!(assessment.degraded_streak, 0);
        }

        // Three controlled degraded trials emit CPU-001 OPEN on the third date.
        let degraded_stats = compute_session_stats(&[125.0; 5]).unwrap();
        let mut last_assessment = None;
        for (i, date) in ["2026-11-07", "2026-11-08", "2026-11-09"]
            .iter()
            .enumerate()
        {
            let (_, assessment) = record_session_tx(
                &mut db,
                false,
                SessionRole::Evaluation,
                false,
                SessionOutcome::Completed,
                None,
                &format!("{date}T10:00:00Z"),
                600_000 + i as i64 * 86_400,
                date,
                &ctx,
                Some(&degraded_stats),
                MetricKind::Latency,
            )
            .unwrap();
            if i < 2 {
                assert!(assessment.finding.is_none());
            }
            last_assessment = Some(assessment);
        }
        let finding = last_assessment.unwrap().finding.unwrap();
        assert_eq!(finding.rule_id, "CPU-001");
        assert_eq!(
            finding.state,
            unfalter_core::baseline::FindingLifecycle::Open
        );
    }
}
