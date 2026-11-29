use tauri::WebviewWindow;
use unfalter_cli::dashboard::startup::StartupRecoveryStatus;

#[cfg(not(all(windows, feature = "recovery-lab")))]
const UNAVAILABLE: &str = "Startup recovery is available in the opt-in Windows Recovery Lab build.";

#[tauri::command]
pub(super) async fn read_startup_recovery() -> Result<Option<StartupRecoveryStatus>, &'static str> {
    #[cfg(all(windows, feature = "recovery-lab"))]
    return tauri::async_runtime::spawn_blocking(|| {
        use unfalter_cli::dashboard::startup::StartupRecoveryState::*;

        let status = unfalter_cli::recovery::desktop::status()?;
        Ok(Some(StartupRecoveryStatus {
            task_path: status.task_path,
            state: match status.state {
                "enabled" => Enabled,
                "disabled" => Disabled,
                _ => Unavailable,
            },
            undo_id: status.undo_id,
            needs_reconcile: status.needs_reconcile,
        }))
    })
    .await
    .map_err(|_| "Startup recovery status could not be read.")?;

    #[cfg(not(all(windows, feature = "recovery-lab")))]
    Ok(None)
}

#[tauri::command]
pub(super) async fn disable_startup_entry(
    window: WebviewWindow,
) -> Result<&'static str, &'static str> {
    #[cfg(all(windows, feature = "recovery-lab"))]
    return change(window, None).await;

    #[cfg(not(all(windows, feature = "recovery-lab")))]
    {
        let _ = window;
        Err(UNAVAILABLE)
    }
}

#[tauri::command]
pub(super) async fn undo_startup_entry(
    window: WebviewWindow,
    operation_id: String,
) -> Result<&'static str, &'static str> {
    #[cfg(all(windows, feature = "recovery-lab"))]
    return change(window, Some(operation_id)).await;

    #[cfg(not(all(windows, feature = "recovery-lab")))]
    {
        let _ = (window, operation_id);
        Err(UNAVAILABLE)
    }
}

#[tauri::command]
pub(super) async fn reconcile_startup_entry() -> Result<&'static str, &'static str> {
    #[cfg(all(windows, feature = "recovery-lab"))]
    return tauri::async_runtime::spawn_blocking(unfalter_cli::recovery::desktop::reconcile)
        .await
        .map_err(|_| "Startup recovery could not finish checking the task.")?;

    #[cfg(not(all(windows, feature = "recovery-lab")))]
    Err(UNAVAILABLE)
}

#[cfg(all(windows, feature = "recovery-lab"))]
async fn change(window: WebviewWindow, undo: Option<String>) -> Result<&'static str, &'static str> {
    use std::sync::Mutex;
    use unfalter_cli::recovery::desktop;

    static CHANGE: Mutex<()> = Mutex::new(());
    tauri::async_runtime::spawn_blocking(move || {
        let _change = CHANGE
            .try_lock()
            .map_err(|_| "Another startup change is open.")?;
        let mut dialog_error = None;
        let approve = |proposal: &desktop::Prompt| match approve_change(&window, proposal) {
            Ok(answer) => answer,
            Err(error) => {
                dialog_error = Some(error);
                false
            }
        };
        let result = match undo {
            Some(id) => desktop::undo(&id, approve),
            None => desktop::disable(approve),
        };
        dialog_error.map_or(result, Err)
    })
    .await
    .map_err(|_| "The startup change could not finish.")?
}

#[cfg(all(windows, feature = "recovery-lab"))]
fn approve_change(
    window: &WebviewWindow,
    proposal: &unfalter_cli::recovery::desktop::Prompt,
) -> Result<bool, &'static str> {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let hwnd = window
        .hwnd()
        .map_err(|_| "The Unfalter window is unavailable.")?;
    // SAFETY: No inputs are passed to GetForegroundWindow. The HWND comes from Tauri.
    if unsafe { GetForegroundWindow() } != hwnd.0 {
        return Err("Bring Unfalter to the foreground to confirm the startup change.");
    }
    let (action, states, effect) = if proposal.restoring {
        (
            "Restore startup task",
            "Disabled → Enabled",
            "Restore its ability to run at your next sign-in.",
        )
    } else {
        (
            "Disable startup task",
            "Enabled → Disabled",
            "Prevent this task from running at later sign-ins. Undo requires fresh confirmation.",
        )
    };
    let prompt = format!(
        "{action}?\n\nTask: {}\nScope: Your Windows account\nAction: Windows System32 whoami.exe\nState: {states}\n\n{effect}\nOnly the task's enabled flag changes.\nAuthorization: {}\nExpires: {}",
        proposal.task_path, proposal.plan_id, proposal.expires_at_utc
    );
    super::actions::confirm(window, action, action, prompt)
}
