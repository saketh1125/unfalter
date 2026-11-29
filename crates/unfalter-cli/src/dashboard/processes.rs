use std::io;

use serde::Serialize;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as native;
#[cfg(windows)]
use windows as native;

const MAX_PROCESSES: usize = 4096;

#[cfg(windows)]
pub(super) use windows::current_session_images;

/// Process working sets and observed review signals.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct ProcessSnapshot {
    pub processes: Vec<ProcessEntry>,
    pub source: &'static str,
}

/// One local process. Stop eligibility is checked again when applying a request.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct ProcessEntry {
    pub pid: u32,
    pub parent_pid: Option<u32>,
    pub identity: String,
    pub name: String,
    pub path: Option<String>,
    pub memory_bytes: Option<u64>,
    pub review: Option<String>,
    pub can_stop: bool,
}

/// Show a one-shot process list ordered by resident memory.
pub fn list_processes() -> io::Result<ProcessSnapshot> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let mut processes = native::list()?;
        processes.sort_unstable_by(|left, right| {
            right
                .memory_bytes
                .cmp(&left.memory_bytes)
                .then_with(|| left.pid.cmp(&right.pid))
        });
        Ok(ProcessSnapshot {
            processes,
            source: native::SOURCE,
        })
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    Err(io::ErrorKind::Unsupported.into())
}

/// Request termination only after verifying the exact native process identity and protections.
pub fn stop_process(pid: u32, identity: &str) -> io::Result<()> {
    if pid <= 4 || pid == std::process::id() || identity.is_empty() {
        return Err(protected());
    }
    #[cfg(any(windows, target_os = "linux"))]
    return native::stop(pid, identity);
    #[cfg(not(any(windows, target_os = "linux")))]
    Err(io::ErrorKind::Unsupported.into())
}

fn protected() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Only supported desktop apps owned by the current standard user can be stopped.",
    )
}

fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "The selected process changed or exited. Refresh and select it again.",
    )
}

fn review(known_app: bool, temporary_path: bool) -> Option<String> {
    if temporary_path {
        return Some("Runs from a temporary directory. Verify why it is running.".into());
    }
    known_app.then(|| "Recognized desktop app. Review it if you did not open it.".into())
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod fixture {
    use std::io;
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::time::{Duration, Instant};

    pub(super) struct DisposableChild(Child);

    impl DisposableChild {
        pub(super) fn launch() -> io::Result<Self> {
            let (_, module) = module_path!()
                .split_once("::")
                .ok_or_else(|| io::Error::other("Missing test module path"))?;
            Command::new(std::env::current_exe()?)
                .args(["--ignored", "--exact"])
                .arg(format!("{module}::await_stop"))
                .env("UNFALTER_PROCESS_STOP_FIXTURE", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(Self)
        }

        pub(super) fn pid(&self) -> u32 {
            self.0.id()
        }

        pub(super) fn is_running(&mut self) -> io::Result<bool> {
            self.0.try_wait().map(|status| status.is_none())
        }

        pub(super) fn wait(&mut self) -> io::Result<ExitStatus> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(status) = self.0.try_wait()? {
                    return Ok(status);
                }
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    impl Drop for DisposableChild {
        fn drop(&mut self) {
            if !matches!(self.0.try_wait(), Ok(Some(_))) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    #[test]
    #[ignore = "disposable subprocess for native stop tests"]
    fn await_stop() {
        if std::env::var_os("UNFALTER_PROCESS_STOP_FIXTURE").is_some() {
            std::thread::sleep(Duration::from_secs(15));
        }
    }
}
