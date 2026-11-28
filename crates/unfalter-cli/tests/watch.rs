#![cfg(feature = "experimental-watch")]

use std::process::Command;

use serde_json::Value;

#[test]
fn foreground_watch_has_typed_platform_coverage_and_does_not_create_state() {
    let state = tempfile::tempdir().unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_unfalter"))
        .args(["watch", "--duration", "1", "--json"])
        .env("XDG_STATE_HOME", state.path())
        .env("LOCALAPPDATA", state.path())
        .output()
        .unwrap();
    let records: Vec<Value> = String::from_utf8(run.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["schema_version"], 1);

    #[cfg(target_os = "linux")]
    match std::fs::read_to_string("/proc/pressure/memory") {
        Ok(_) => {
            assert!(
                run.status.success(),
                "{}",
                String::from_utf8_lossy(&run.stderr)
            );
            assert_eq!(record["status"], "ok");
            assert_eq!(record["data"]["metric_id"], "linux.memory.psi.some.avg10");
            assert_eq!(record["data"]["source"], "linux.proc_pressure_memory");
            assert_eq!(record["data"]["quality"], "VALID");
            assert_eq!(record["data"]["unit"], "percent");
            assert_eq!(record["data"]["interval_seconds"], 10);
            let percent = record["data"]["value"].as_f64().unwrap();
            assert!((0.0..=100.0).contains(&percent));
        }
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            assert_eq!(run.status.code(), Some(3));
            assert_eq!(record["error"]["code"], "PERMISSION_DENIED");
            assert_eq!(record["error"]["observations"][0]["quality"], "DENIED");
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            assert_eq!(run.status.code(), Some(4));
            assert_eq!(record["error"]["code"], "UNSUPPORTED");
        }
        Err(error) => panic!("could not inspect native PSI fixture: {error}"),
    }

    #[cfg(windows)]
    {
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(record["status"], "ok");
        let sample = &record["data"];
        assert_eq!(sample["metric_id"], "windows.memory.available_bytes");
        assert_eq!(sample["source"], "windows.global_memory_status_ex");
        assert_eq!(sample["quality"], "VALID");
        assert_eq!(sample["unit"], "bytes");
        assert!(sample.get("interval_seconds").is_none());
        let bytes = sample["value"].as_f64().unwrap();
        assert!(bytes >= 0.0);
        assert_eq!(bytes.fract(), 0.0);
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    {
        assert_eq!(run.status.code(), Some(4));
        assert_eq!(record["error"]["code"], "UNSUPPORTED");
    }

    assert_eq!(state.path().read_dir().unwrap().count(), 0);
}
