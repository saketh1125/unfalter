use std::io;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{Manager, WebviewWindow, async_runtime::spawn_blocking};
use unfalter_cli::dashboard::{
    cleanup::{CleanupOutcome, CleanupPlan, CleanupPreview, apply_cleanup, scan_cleanup},
    processes::{ProcessSnapshot, list_processes, stop_process},
};

const CLEANUP_LIFETIME: Duration = Duration::from_secs(300);
const PROCESS_CONFIRM_LIFETIME: Duration = Duration::from_secs(120);
const SCAN_AGAIN: &str = "The cleanup scan expired or changed. Scan again before cleaning.";

#[derive(Default)]
pub(super) struct CleanupState(Mutex<CleanupSlot>);

#[derive(Default)]
struct CleanupSlot {
    sequence: u32,
    current: Option<(Instant, CleanupPlan)>,
}

impl CleanupState {
    pub(super) fn advice_preview(&self, scan_id: u32) -> Result<CleanupPreview, &'static str> {
        let slot = self
            .0
            .try_lock()
            .map_err(|_| "A cleanup operation is already running.")?;
        slot.current
            .as_ref()
            .filter(|(expires, _)| scan_id == slot.sequence && Instant::now() < *expires)
            .map(|(_, plan)| plan.display().clone())
            .ok_or(SCAN_AGAIN)
    }
}

#[derive(Default)]
pub(super) struct ProcessAction(Mutex<()>);

#[derive(Serialize)]
pub(super) struct CleanupScan {
    id: u32,
    preview: CleanupPreview,
}

#[tauri::command]
pub(super) async fn scan_storage_cleanup(
    window: WebviewWindow,
) -> Result<CleanupScan, &'static str> {
    spawn_blocking(move || {
        let state = window.state::<CleanupState>();
        let mut slot = state
            .0
            .try_lock()
            .map_err(|_| "A cleanup operation is already running.")?;
        slot.current = None;
        let plan = scan_cleanup().map_err(cleanup_error)?;
        slot.sequence = slot.sequence.wrapping_add(1);
        let scan = CleanupScan {
            id: slot.sequence,
            preview: plan.display().clone(),
        };
        slot.current = Some((Instant::now() + CLEANUP_LIFETIME, plan));
        Ok(scan)
    })
    .await
    .map_err(|_| "The cleanup scan could not finish.")?
}

#[tauri::command]
pub(super) async fn clean_storage(
    window: WebviewWindow,
    scan_id: u32,
    groups: Vec<String>,
) -> Result<Option<CleanupOutcome>, &'static str> {
    spawn_blocking(move || {
        let state = window.state::<CleanupState>();
        let mut slot = state.0.try_lock().map_err(|_| "A cleanup operation is already running.")?;
        if scan_id != slot.sequence {
            return Err(SCAN_AGAIN);
        }
        let (expires, plan) = slot.current.as_ref().filter(|(expires, _)| Instant::now() < *expires).ok_or(SCAN_AGAIN)?;
        let preview = plan.display();
        if groups.is_empty() || groups.len() > preview.groups.len() {
            return Err("Choose one or more scanned categories.");
        }
        let selected: Vec<_> = preview.groups.iter().filter(|group| group.files > 0 && groups.iter().any(|id| id == &group.id)).collect();
        if selected.len() != groups.len() {
            return Err("The selected categories no longer match this scan.");
        }
        let categories = selected.iter().map(|group| format!("• {} ({} files)", group.label, group.files)).collect::<Vec<_>>().join("\n");
        let bytes = selected.iter().fold(0u64, |total, group| total.saturating_add(group.bytes));
        let prompt = format!("Permanently delete the scanned files in these categories?\n\n{categories}\n\nScanned size: {bytes} bytes. Close related apps before deleting their caches.");
        if !confirm(&window, "Clean selected files", "Delete files", prompt)? {
            return Ok(None);
        }
        if Instant::now() >= *expires {
            slot.current = None;
            return Err(SCAN_AGAIN);
        }
        let (_, plan) = slot.current.take().ok_or(SCAN_AGAIN)?;
        apply_cleanup(plan, &groups).map(Some).map_err(cleanup_error)
    })
    .await
    .map_err(|_| "Cleanup could not finish.")?
}

#[tauri::command]
pub(super) async fn read_processes() -> Result<ProcessSnapshot, &'static str> {
    spawn_blocking(|| list_processes().map_err(|_| "The process list could not be read."))
        .await
        .map_err(|_| "The process scan could not finish.")?
}

#[tauri::command]
pub(super) async fn end_process(
    window: WebviewWindow,
    pid: u32,
    identity: String,
) -> Result<bool, &'static str> {
    spawn_blocking(move || {
        let state = window.state::<ProcessAction>();
        let _action = state
            .0
            .try_lock()
            .map_err(|_| "Another process action is already open.")?;
        let snapshot = list_processes().map_err(|_| "The process list could not be read.")?;
        let process = snapshot
            .processes
            .iter()
            .find(|process| process.pid == pid && process.identity == identity && process.can_stop)
            .ok_or("This process exited, changed, or is protected. Refresh the list.")?;
        let name: String = process
            .name
            .chars()
            .filter(|character| !character.is_control())
            .take(120)
            .collect();
        let effect = if cfg!(windows) {
            "Windows will force-end this one process. Save your work first."
        } else {
            "Linux will send a stop signal to this one process. Save your work first."
        };
        let prompt = format!(
            "End {} (PID {pid})?\n\n{}\n\n{effect}",
            name,
            process
                .path
                .as_deref()
                .unwrap_or("Executable path unavailable")
        );
        let deadline = Instant::now() + PROCESS_CONFIRM_LIFETIME;
        if !confirm(&window, "End selected process", "End process", prompt)? {
            return Ok(false);
        }
        if Instant::now() >= deadline {
            return Err("The confirmation expired. Refresh the process list and try again.");
        }
        stop_process(pid, &identity).map_err(process_error)?;
        Ok(true)
    })
    .await
    .map_err(|_| "The process action could not finish.")?
}

#[cfg(windows)]
pub(super) fn confirm(
    window: &WebviewWindow,
    title: &str,
    _action: &str,
    message: String,
) -> Result<bool, &'static str> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW,
    };

    let window = window
        .hwnd()
        .map_err(|_| "Could not open the confirmation dialog.")?;
    let title: Vec<_> = title.encode_utf16().chain([0]).collect();
    let message: Vec<_> = message.encode_utf16().chain([0]).collect();
    // SAFETY: The owner window is live and both strings are NUL-terminated.
    let answer = unsafe {
        MessageBoxW(
            window.0,
            message.as_ptr(),
            title.as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        )
    };
    if answer == 0 {
        return Err("Could not open the confirmation dialog.");
    }
    Ok(answer == IDYES)
}

#[cfg(target_os = "linux")]
fn confirm(
    _window: &WebviewWindow,
    title: &str,
    action: &str,
    message: String,
) -> Result<bool, &'static str> {
    use std::process::{Command, Stdio};

    let status = Command::new("/usr/bin/zenity")
        .args([
            "--question",
            "--no-markup",
            "--default-cancel",
            "--timeout=120",
            "--cancel-label=Cancel",
        ])
        .arg(format!("--title={title}"))
        .arg(format!("--ok-label={action}"))
        .arg(format!("--text={message}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| "Could not open the confirmation dialog. Verify Zenity is installed.")?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1 | 5) => Ok(false),
        _ => Err("The confirmation dialog did not complete."),
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn confirm(
    _window: &WebviewWindow,
    _title: &str,
    _action: &str,
    _message: String,
) -> Result<bool, &'static str> {
    Err("Confirming this action is unavailable on this system.")
}

fn cleanup_error(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::PermissionDenied => {
            "Cleanup is available to the signed-in user with normal permissions."
        }
        io::ErrorKind::Unsupported => "Storage cleanup is unavailable on this system.",
        _ => "Cleanup could not complete. Scan again to see the current files.",
    }
}

fn process_error(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::PermissionDenied => {
            "The process is protected or your account cannot end it."
        }
        io::ErrorKind::Unsupported => "This system cannot safely stop the selected process.",
        _ => "The process exited or changed, or the stop request failed. Refresh the list.",
    }
}
