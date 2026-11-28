#![cfg(any(target_os = "windows", target_os = "linux"))]

use serde_json::Value;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const COLLECT: &[&str] = &["collect", "--tier", "light", "--json"];
const EXPORT: &[&str] = &["export", "--json"];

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
fn export_without_history_does_not_create_state() {
    let temp = tempfile::tempdir().unwrap();
    let response = json(temp.path(), EXPORT, 6);
    assert_eq!(response["status"], "error");
    assert_eq!(response["error"]["code"], "NO_HISTORY");
    assert!(fs::read_dir(temp.path()).unwrap().next().is_none());
}

#[test]
fn report_and_export_use_the_latest_collection_and_check_leaves_history_unchanged() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let first = json(home, COLLECT, 0);
    let second = json(home, COLLECT, 0);
    let run_id = first["data"]["run_id"].as_u64().unwrap();
    assert_eq!(second["data"]["run_id"], run_id + 1);
    assert!(matches!(second["status"].as_str(), Some("ok" | "partial")));
    assert!(second["data"]["findings"].is_array());
    let observations = second["data"]["observations"].as_array().unwrap();
    assert!(observations.iter().any(|observation| {
        observation["metric_id"] == "volume.available_ratio" && observation["quality"] == "VALID"
    }));

    let database = state_dir(home).join("history.sqlite3");
    let before = fs::read(&database).unwrap();
    json(home, &["check", "--json"], 0);

    let exported = json(home, EXPORT, 0);
    assert_eq!(exported["data"], second["data"]);
    assert_eq!(exported["status"], second["status"]);
    assert_ne!(exported["request_id"], second["request_id"]);

    let output = command(home, &["report", "--output", "report.html"])
        .output()
        .unwrap();
    assert_exit(&output, 0);
    let html = fs::read_to_string(home.join("report.html")).unwrap();
    let sampled_at = exported["data"]["sampled_at_utc"].as_str().unwrap();
    assert!(html.trim_start().starts_with("<!doctype html>"));
    assert!(html.trim_end().ends_with("</html>"));
    assert!(html.contains(&format!("<time datetime=\"{sampled_at}\">")));
    assert!(html.contains("System volume available space"));
    assert!(html.contains("default-src 'none'"));
    assert_eq!(fs::read(&database).unwrap(), before);
}

#[test]
fn report_preserves_an_existing_output_file() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    json(home, COLLECT, 0);
    let path = home.join("report.html");
    fs::write(&path, "existing report").unwrap();

    let output = command(home, &["report", "--output", "report.html"])
        .output()
        .unwrap();
    assert_exit(&output, 6);
    assert_eq!(fs::read_to_string(&path).unwrap(), "existing report");
}

#[test]
fn collect_rejects_a_held_writer_lease_without_inserting_a_run() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let first = json(home, COLLECT, 0);
    let lease = File::options()
        .read(true)
        .write(true)
        .open(state_dir(home).join("collect.lock"))
        .unwrap();
    lease.try_lock().unwrap();

    let response = json(home, COLLECT, 5);
    assert_eq!(response["status"], "error");
    assert_eq!(json(home, EXPORT, 0)["data"], first["data"]);

    drop(lease);
    let next = json(home, COLLECT, 0);
    let run_id = first["data"]["run_id"].as_u64().unwrap();
    assert_eq!(next["data"]["run_id"], run_id + 1);
}

#[test]
fn scheduled_collection_records_launch_and_skip_telemetry_in_status() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();

    let first_sched = json(
        home,
        &["collect", "--tier", "light", "--scheduled", "--json"],
        0,
    );
    if first_sched["status"] == "skipped" {
        assert_eq!(first_sched["data"]["reason"], "no_interactive_session");
        // Without a DB, no_interactive_session leaves state clean; once history exists, it records skips.
        json(home, COLLECT, 0);
        let second_sched = json(
            home,
            &["collect", "--tier", "light", "--scheduled", "--json"],
            0,
        );
        assert_eq!(second_sched["status"], "skipped");
        assert_eq!(second_sched["data"]["reason"], "no_interactive_session");

        let status = json(home, &["status", "--json"], 0);
        let telemetry = &status["data"]["scheduler_telemetry"];
        assert_eq!(telemetry["launch_count"], 1);
        assert_eq!(telemetry["work_saved_count"], 0);
        assert_eq!(telemetry["skipped_no_session_count"], 1);
    } else {
        assert!(matches!(
            first_sched["status"].as_str(),
            Some("ok" | "partial")
        ));
        let second_sched = json(
            home,
            &["collect", "--tier", "light", "--scheduled", "--json"],
            0,
        );
        assert_eq!(second_sched["status"], "skipped");
        assert_eq!(second_sched["data"]["reason"], "not_due");

        let status = json(home, &["status", "--json"], 0);
        let telemetry = &status["data"]["scheduler_telemetry"];
        assert_eq!(telemetry["launch_count"], 2);
        assert_eq!(telemetry["work_saved_count"], 1);
        assert_eq!(telemetry["skipped_not_due_count"], 1);
    }
}
