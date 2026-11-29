use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{Manager, State, WebviewWindow, async_runtime, ipc::Channel};
use unfalter_cli::dashboard::slowdown::{SlowdownCapture, record_slowdown};

#[derive(Default)]
pub(super) struct CaptureState {
    next_id: AtomicU32,
    active: Mutex<Option<(u32, Arc<AtomicBool>)>>,
}

#[cfg(windows)]
impl CaptureState {
    pub(super) fn cancel_active(&self) {
        if let Ok(active) = self.active.lock()
            && let Some((_, cancel)) = active.as_ref()
        {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum CaptureResult {
    Completed { capture: SlowdownCapture },
    Canceled,
    Failed { message: &'static str },
}

#[tauri::command]
pub(super) fn start_slowdown(
    window: WebviewWindow,
    result: Channel<CaptureResult>,
) -> Result<u32, &'static str> {
    if !cfg!(any(windows, target_os = "linux")) {
        return Err("Slowdown recording is unavailable on this platform.");
    }
    let state = window.state::<CaptureState>();
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .active
            .lock()
            .map_err(|_| "Reopen Unfalter to record again.")?;
        if active.is_some() {
            return Err("A slowdown recording is already running.");
        }
        *active = Some((id, Arc::clone(&cancel)));
    }

    async_runtime::spawn(async move {
        let worker_cancel = Arc::clone(&cancel);
        let capture = async_runtime::spawn_blocking(move || record_slowdown(&worker_cancel)).await;
        let state = window.state::<CaptureState>();
        let canceled = state.active.lock().is_ok_and(|mut active| {
            let canceled = cancel.load(Ordering::Relaxed);
            *active = None;
            canceled
        });
        let response = match capture {
            _ if canceled => CaptureResult::Canceled,
            Ok(Ok(capture)) => CaptureResult::Completed { capture },
            Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => CaptureResult::Canceled,
            Ok(Err(error)) if error.kind() == io::ErrorKind::TimedOut => CaptureResult::Failed {
                message: "No usable intervals were recorded. Keep the computer awake and try again.",
            },
            _ => CaptureResult::Failed {
                message: "Unfalter could not record system activity.",
            },
        };
        let _ = result.send(response);
    });
    Ok(id)
}

#[tauri::command]
pub(super) fn cancel_slowdown(state: State<'_, CaptureState>, id: u32) -> Result<(), &'static str> {
    let active = state
        .active
        .lock()
        .map_err(|_| "Reopen Unfalter to record again.")?;
    if let Some((current, cancel)) = active.as_ref()
        && *current == id
    {
        cancel.store(true, Ordering::Relaxed);
    }
    Ok(())
}
