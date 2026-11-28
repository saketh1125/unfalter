#![cfg(any(target_os = "windows", target_os = "linux"))]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rusqlite::{Connection, params};
use serde_json::Value;

fn command(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_unfalter"));
    command
        .args(args)
        .env("XDG_STATE_HOME", home)
        .env("LOCALAPPDATA", home)
        .current_dir(home);
    command
}

fn state_dir(home: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    let dirname = "Unfalter";
    #[cfg(target_os = "linux")]
    let dirname = "unfalter";
    home.join(dirname)
}

fn json(home: &Path, args: &[&str], exit_code: i32) -> Value {
    let output = command(home, args).output().unwrap();
    assert_exit(&output, exit_code);
    let response: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON ({error}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(response["schema_version"], 1);
    response
}

fn assert_exit(output: &Output, exit_code: i32) {
    assert_eq!(
        output.status.code(),
        Some(exit_code),
        "stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn status_without_history_does_not_create_state() {
    let temp = tempfile::tempdir().unwrap();
    let response = json(temp.path(), &["status", "--json"], 0);
    assert_eq!(response["data"]["history_available"], false);
    assert_eq!(response["data"]["baseline"]["maturity"], "UNCALIBRATED");
    assert!(fs::read_dir(temp.path()).unwrap().next().is_none());
}

#[test]
fn unsupported_benchmark_tiers_exit_four() {
    let temp = tempfile::tempdir().unwrap();
    let cal = json(
        temp.path(),
        &["calibrate", "--tier", "standard", "--json"],
        4,
    );
    assert_eq!(cal["status"], "error");
    assert_eq!(cal["error"]["code"], "UNSUPPORTED_TIER");

    let bench = json(temp.path(), &["benchmark", "--tier", "deep", "--json"], 4);
    assert_eq!(bench["status"], "error");
    assert_eq!(bench["error"]["code"], "UNSUPPORTED_TIER");
    assert!(fs::read_dir(temp.path()).unwrap().next().is_none());
}

#[test]
fn calibrate_records_five_repeats_and_same_day_repeat_does_not_promote() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();

    let first = json(home, &["calibrate", "--json"], 0);
    let session = &first["data"]["session"];
    assert_eq!(session["role"], "calibration");
    assert_eq!(session["outcome"], "completed");
    let repeats = session["stats"]["repeats_ms"].as_array().unwrap();
    assert_eq!(repeats.len(), 5);
    assert!(repeats.iter().all(|v| v.as_f64().is_some_and(|x| x > 0.0)));

    let first_eligible = session["eligible_context"].as_bool().unwrap();
    if first_eligible {
        assert_eq!(session["counts_toward_baseline"], true);
        assert_eq!(first["data"]["baseline"]["maturity"], "PROVISIONAL");
        assert_eq!(
            first["data"]["baseline"]["active_candidate"]["sessions_completed"],
            1
        );
    } else {
        assert_eq!(session["counts_toward_baseline"], false);
        assert!(
            !session["ineligibility_reasons"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(first["data"]["baseline"]["maturity"], "UNCALIBRATED");
    }

    // Same UTC date duplicate never promotes past 1 (and if first was eligible, second is duplicate).
    let second = json(home, &["calibrate", "--json"], 0);
    let second_eligible = second["data"]["session"]["eligible_context"]
        .as_bool()
        .unwrap();
    if first_eligible {
        assert_eq!(second["data"]["session"]["counts_toward_baseline"], false);
        assert_eq!(second["data"]["baseline"]["maturity"], "PROVISIONAL");
        assert_eq!(
            second["data"]["baseline"]["active_candidate"]["sessions_completed"],
            1
        );
        if second_eligible {
            assert!(
                second["data"]["session"]["ineligibility_reasons"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r == "duplicate_utc_date")
            );
        }
    } else if second_eligible {
        assert_eq!(second["data"]["session"]["counts_toward_baseline"], true);
        assert_eq!(second["data"]["baseline"]["maturity"], "PROVISIONAL");
        assert_eq!(
            second["data"]["baseline"]["active_candidate"]["sessions_completed"],
            1
        );
    } else {
        assert_eq!(second["data"]["session"]["counts_toward_baseline"], false);
        assert_eq!(second["data"]["baseline"]["maturity"], "UNCALIBRATED");
    }

    // Running `check --json` leaves the history DB untouched.
    let db_path = state_dir(home).join("history.sqlite3");
    let before = fs::read(&db_path).unwrap();
    json(home, &["check", "--json"], 0);
    assert_eq!(fs::read(&db_path).unwrap(), before);
}

#[test]
fn calibrate_rejects_held_writer_lease() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    json(home, &["collect", "--tier", "light", "--json"], 0);

    let lease = File::options()
        .read(true)
        .write(true)
        .open(state_dir(home).join("collect.lock"))
        .unwrap();
    lease.try_lock().unwrap();

    let busy = json(home, &["calibrate", "--json"], 5);
    assert_eq!(busy["status"], "error");
    assert_eq!(busy["error"]["code"], "HISTORY_BUSY");
    drop(lease);
}

#[test]
fn v1_database_migrates_with_backup_and_preserves_export_and_report() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let dir = state_dir(home);
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("history.sqlite3");

    let observation_json = r#"{"id":"system-volume:volume.available_ratio","metric_id":"volume.available_ratio","entity_id":"system-volume","sampled_at_utc":"2026-11-28T00:00:00Z","source":"fixture.volume","quality":"VALID","capability":"AVAILABLE","unit":"ratio","value":0.25,"numerator":25,"denominator":100,"input_unit":"bytes"}"#;
    {
        let mut db = Connection::open(&db_path).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .unwrap();
        let tx = db.transaction().unwrap();
        tx.execute_batch(
            "CREATE TABLE runs (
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
            ) WITHOUT ROWID;",
        )
        .unwrap();
        tx.pragma_update(None, "application_id", 0x554E_464Ci32)
            .unwrap();
        tx.pragma_update(None, "user_version", 1u32).unwrap();
        tx.execute(
            "INSERT INTO runs(sampled_at_utc, sampled_at_unix) VALUES (?1, ?2)",
            params!["2026-11-28T00:00:00Z", 1_795_824_000i64],
        )
        .unwrap();
        let run_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO observations(run_id, ordinal, evidence) VALUES (?1, 0, ?2)",
            params![run_id, observation_json],
        )
        .unwrap();
        tx.commit().unwrap();
    }

    let pre_export = json(home, &["export", "--json"], 0);
    assert!(!dir.join("history.v1-backup.sqlite3").exists());

    // Running calibrate migrates v1 -> v2 after creating & verifying backup.
    json(home, &["calibrate", "--json"], 0);
    assert!(dir.join("history.v1-backup.sqlite3").exists());

    // Previously collected v1 snapshot exports identically after migration.
    let post_export = json(home, &["export", "--json"], 0);
    assert_eq!(post_export["data"], pre_export["data"]);
    assert_eq!(post_export["status"], pre_export["status"]);

    let report_out = command(home, &["report", "--output", "saved.html"])
        .output()
        .unwrap();
    assert_exit(&report_out, 0);
    assert!(home.join("saved.html").exists());
}
