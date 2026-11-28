#![cfg(any(target_os = "windows", target_os = "linux"))]

use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "unfalter-native-check-{}-{timestamp}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_unfalter"));
    command.arg("check");
    command
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON output ({error}); stdout: {}; stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[test]
fn native_json_reports_available_volume_without_writing_state() {
    let temp = TestDirectory::new();
    let state_home = temp.0.join("state");
    let local_app_data = temp.0.join("local-app-data");
    let cwd = temp.0.join("cwd");
    for path in [&state_home, &local_app_data, &cwd] {
        fs::create_dir(path).unwrap();
    }

    let output = check()
        .arg("--json")
        .env("XDG_STATE_HOME", &state_home)
        .env("LOCALAPPDATA", &local_app_data)
        .current_dir(&cwd)
        .output()
        .unwrap();
    let response = json(&output);
    assert!(output.status.success(), "{response}");
    assert_eq!(response["schema_version"], 1);
    assert!(
        response["request_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(matches!(
        response["status"].as_str(),
        Some("ok" | "partial")
    ));

    let observations = response["data"]["observations"].as_array().unwrap();
    let volume = observations
        .iter()
        .find(|observation| {
            observation["metric_id"] == "volume.available_ratio"
                && observation["quality"] == "VALID"
        })
        .unwrap_or_else(|| panic!("missing a valid volume observation: {response}"));
    let available = volume["numerator"].as_u64().unwrap();
    let capacity = volume["denominator"].as_u64().unwrap();
    assert!(capacity > 0 && available <= capacity, "{volume}");
    let ratio = volume["value"].as_f64().unwrap();
    assert!((0.0..=1.0).contains(&ratio), "{volume}");
    assert!(response["data"]["findings"].is_array());

    for path in [&state_home, &local_app_data, &cwd] {
        assert!(fs::read_dir(path).unwrap().next().is_none(), "{path:?}");
    }
    assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 3);
}

#[test]
fn html_check_emits_an_html_document() {
    let output = check().arg("--html").output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let html = String::from_utf8(output.stdout)
        .unwrap()
        .to_ascii_lowercase();
    assert!(html.trim_start().starts_with("<!doctype html>"));
    assert!(html.trim_end().ends_with("</html>"));
}

#[test]
fn conflicting_formats_emit_json_and_exit_two() {
    let output = check().args(["--json", "--html"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let response = json(&output);
    assert_eq!(response["schema_version"], 1);
    assert_eq!(response["status"], "error");
    assert!(
        response["error"]["code"]
            .as_str()
            .is_some_and(|code| !code.is_empty())
    );
}
