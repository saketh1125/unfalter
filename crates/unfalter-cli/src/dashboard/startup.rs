use std::io;

use serde::Serialize;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

/// Startup configuration visible to the current account and coverage for each source.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct StartupSnapshot {
    pub entries: Vec<StartupEntry>,
    pub coverage: Vec<StartupCoverage>,
    pub attribution: StartupCoverageStatus,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct StartupEntry {
    pub id: String,
    pub name: String,
    pub source: StartupSource,
    pub state: StartupState,
    pub evidence: StartupEvidence,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct StartupCoverage {
    pub source: StartupSource,
    pub status: StartupCoverageStatus,
    pub detail: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub enum StartupSource {
    RegistryUserRun,
    RegistryUserRunOnce,
    RegistryMachineRun,
    RegistryMachineRunOnce,
    RegistryMachineRun32,
    RegistryMachineRunOnce32,
    StartupUserFolder,
    StartupCommonFolder,
    ScheduledLogonTasks,
    XdgUserAutostart,
    XdgSystemAutostart,
    SystemdUserUnits,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub enum StartupState {
    Configured,
    Enabled,
    Disabled,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub enum StartupEvidence {
    ConfigurationOnly,
    RunningExecutableMatch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub enum StartupCoverageStatus {
    Available,
    Partial,
    Unavailable,
    Unsupported,
}

/// Display state for the single task supported by the opt-in Windows preview.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct StartupRecoveryStatus {
    pub task_path: String,
    pub state: StartupRecoveryState,
    pub undo_id: Option<String>,
    pub needs_reconcile: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub enum StartupRecoveryState {
    Enabled,
    Disabled,
    Unavailable,
}

#[cfg(any(all(windows, test), not(any(windows, target_os = "linux"))))]
const WINDOWS_SOURCES: [StartupSource; 9] = [
    StartupSource::RegistryUserRun,
    StartupSource::RegistryUserRunOnce,
    StartupSource::RegistryMachineRun,
    StartupSource::RegistryMachineRunOnce,
    StartupSource::RegistryMachineRun32,
    StartupSource::RegistryMachineRunOnce32,
    StartupSource::StartupUserFolder,
    StartupSource::StartupCommonFolder,
    StartupSource::ScheduledLogonTasks,
];

/// Read startup configuration without launching entries or changing their settings.
pub fn read_startup() -> io::Result<StartupSnapshot> {
    #[cfg(windows)]
    return Ok(windows::read());

    #[cfg(target_os = "linux")]
    return Ok(linux::read());

    #[cfg(not(any(windows, target_os = "linux")))]
    Ok(StartupSnapshot {
        entries: Vec::new(),
        attribution: StartupCoverageStatus::Unsupported,
        coverage: WINDOWS_SOURCES
            .into_iter()
            .map(|source| StartupCoverage {
                source,
                status: StartupCoverageStatus::Unsupported,
                detail: None,
            })
            .collect(),
    })
}

/// Open the operating system's Startup Apps settings.
pub fn open_startup_settings() -> io::Result<()> {
    #[cfg(windows)]
    return windows::open_startup_settings();

    #[cfg(not(windows))]
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, not(any(windows, target_os = "linux"))))]
mod tests {
    use super::*;

    #[test]
    fn startup_sources_report_unsupported() -> io::Result<()> {
        let snapshot = read_startup()?;
        assert!(snapshot.entries.is_empty());
        assert_eq!(snapshot.coverage.len(), WINDOWS_SOURCES.len());
        for source in snapshot.coverage {
            assert_eq!(source.status, StartupCoverageStatus::Unsupported);
        }
        assert_eq!(
            open_startup_settings().unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        Ok(())
    }
}
