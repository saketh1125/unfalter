use std::cell::RefCell;
use std::io;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Mutex, TryLockError};
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, PhysicalPosition};
use unfalter_cli::dashboard::quick_view::{ActivitySampler, QuickActivity};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DC_BRUSH, GetMonitorInfoW, GetStockObject, HDC, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, SetBkColor, SetDCBrushColor, SetTextColor,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DialogBoxParamW, EndDialog, GWLP_USERDATA, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST,
    IDCANCEL, IDOK, PostMessageW, SPI_GETHIGHCONTRAST, SWP_NOACTIVATE, SWP_NOSIZE, SetDlgItemTextW,
    SetWindowLongPtrW, SetWindowPos, SystemParametersInfoW, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLORDLG, WM_CTLCOLORSTATIC, WM_INITDIALOG, WM_NCDESTROY,
};

const SAMPLE_READY: u32 = WM_APP + 1;
const DISMISS: u32 = WM_APP + 2;
const MONITOR_RESOURCE: u16 = 900;
const VALUE_IDS: [i32; 6] = [101, 102, 103, 104, 105, 106];
const REFRESH: Duration = Duration::from_secs(4);
static OPEN: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicUsize = AtomicUsize::new(0);
static SAMPLING: Mutex<()> = Mutex::new(());

pub(super) fn toggle(app: &AppHandle, anchor: PhysicalPosition<f64>) -> io::Result<()> {
    if dismiss() || OPEN.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let app = app.clone();
    let result = thread::Builder::new()
        .name("unfalter-monitor".into())
        .spawn(move || {
            let result = show(anchor);
            OPEN.store(false, Ordering::Release);
            match result {
                Ok(IDOK) => super::show_dashboard(&app),
                Ok(_) => {}
                Err(error) => eprintln!("Could not open the Unfalter monitor: {error}"),
            }
        });
    if result.is_err() {
        OPEN.store(false, Ordering::Release);
    }
    result.map(|_| ())
}

pub(super) fn dismiss() -> bool {
    let window = WINDOW.load(Ordering::Acquire) as HWND;
    // SAFETY: Posting does not dereference the handle and a closed window rejects the message.
    !window.is_null() && unsafe { PostMessageW(window, DISMISS, 0, 0) } != 0
}

struct Dialog {
    anchor: POINT,
    dark: bool,
    inbox: Receiver<QuickActivity>,
    sampler: RefCell<Option<(Receiver<()>, SyncSender<QuickActivity>)>>,
}

fn show(anchor: PhysicalPosition<f64>) -> io::Result<i32> {
    let (cancel, stop) = mpsc::channel();
    let (outbox, inbox) = mpsc::sync_channel(1);
    let context = Dialog {
        anchor: POINT {
            x: anchor.x.round() as i32,
            y: anchor.y.round() as i32,
        },
        dark: !high_contrast(),
        inbox,
        sampler: RefCell::new(Some((stop, outbox))),
    };
    // SAFETY: The dialog resource is part of this binary. DialogBoxParamW runs its
    // message loop synchronously, so context lives through every callback.
    let result = unsafe {
        DialogBoxParamW(
            GetModuleHandleW(std::ptr::null()),
            usize::from(MONITOR_RESOURCE) as *const u16,
            null_mut(),
            Some(dialog_proc),
            std::ptr::from_ref(&context) as LPARAM,
        )
    };
    drop(cancel);
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result as i32)
    }
}

unsafe extern "system" fn dialog_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == WM_INITDIALOG {
        // SAFETY: DialogBoxParamW supplied the live instance for this dialog.
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, lparam) };
    }
    // SAFETY: This slot is null before initialization and otherwise points to Dialog
    // for the duration of the modal message loop on this thread.
    let context = unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const Dialog).as_ref() };
    match (message, context) {
        (WM_INITDIALOG, Some(context)) => {
            WINDOW.store(window.addr(), Ordering::Release);
            if context.dark {
                crate::set_caption_colors(window);
            }
            place(window, context.anchor);
            if let Some((stop, outbox)) = context.sampler.borrow_mut().take() {
                let target = window.addr();
                if thread::Builder::new()
                    .name("unfalter-monitor-sample".into())
                    .spawn(move || sample(target, stop, outbox))
                    .is_err()
                {
                    set_values(window, VALUE_IDS.map(|_| "Unavailable".into()));
                }
            }
            1
        }
        (WM_CTLCOLORDLG | WM_CTLCOLORSTATIC, Some(context)) if context.dark => {
            let dc = wparam as HDC;
            // SAFETY: Windows supplied a live paint DC. The stock brush is system-owned.
            unsafe {
                SetTextColor(dc, 0x00ef_efef);
                SetBkColor(dc, 0x001b_1b1b);
                SetDCBrushColor(dc, 0x001b_1b1b);
                GetStockObject(DC_BRUSH) as isize
            }
        }
        (SAMPLE_READY, Some(context)) => {
            if let Ok(activity) = context.inbox.try_recv() {
                set_values(window, values(&activity));
            }
            1
        }
        (WM_COMMAND, _) if matches!(i32::from(wparam as u16), IDOK | IDCANCEL) => {
            // SAFETY: This command is handled by the modal dialog that owns window.
            unsafe { EndDialog(window, i32::from(wparam as u16) as isize) };
            1
        }
        (WM_CLOSE | DISMISS, _) => {
            // SAFETY: window is the live modal dialog receiving the close request.
            unsafe { EndDialog(window, IDCANCEL as isize) };
            1
        }
        (WM_NCDESTROY, _) => {
            WINDOW.store(0, Ordering::Release);
            0
        }
        _ => 0,
    }
}

fn high_contrast() -> bool {
    let mut settings = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: Windows writes the fixed-size structure supplied by the caller.
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            settings.cbSize,
            std::ptr::from_mut(&mut settings).cast(),
            0,
        )
    };
    result != 0 && settings.dwFlags & HCF_HIGHCONTRASTON != 0
}

fn place(window: HWND, anchor: POINT) {
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut rect = RECT::default();
    // SAFETY: The output structures are writable. The dialog exists on this thread.
    unsafe {
        if GetMonitorInfoW(
            MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        ) == 0
            || GetWindowRect(window, &mut rect) == 0
        {
            return;
        }
        let work = monitor.rcWork;
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        let x = (anchor.x - width).clamp(work.left, (work.right - width).max(work.left));
        let y = (anchor.y - height - 6).clamp(work.top, (work.bottom - height).max(work.top));
        SetWindowPos(
            window,
            HWND_TOPMOST,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

fn sample(target: usize, stop: Receiver<()>, outbox: SyncSender<QuickActivity>) {
    let _guard = loop {
        match SAMPLING.try_lock() {
            Ok(guard) => break guard,
            Err(TryLockError::WouldBlock)
                if stop.recv_timeout(Duration::from_millis(200))
                    == Err(RecvTimeoutError::Timeout) => {}
            Err(_) => return,
        }
    };
    let sampler = ActivitySampler::default();
    let mut delay = Duration::from_millis(350);
    while stop.recv_timeout(delay) == Err(RecvTimeoutError::Timeout) {
        match outbox.try_send(sampler.sample()) {
            Ok(()) => {
                // SAFETY: This is a private signal without a pointer payload.
                if unsafe { PostMessageW(target as HWND, SAMPLE_READY, 0, 0) } == 0 {
                    break;
                }
            }
            Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => break,
        }
        delay = REFRESH;
    }
}

fn set_values(window: HWND, values: [String; 6]) {
    for (control, value) in VALUE_IDS.into_iter().zip(values) {
        let text: Vec<u16> = value.encode_utf16().chain([0]).collect();
        // SAFETY: window is live and text is NUL-terminated throughout the call.
        unsafe { SetDlgItemTextW(window, control, text.as_ptr()) };
    }
}

fn values(activity: &QuickActivity) -> [String; 6] {
    let percentage = |value: Option<f64>| {
        value.map_or_else(|| "Unavailable".into(), |value| format!("{value:.0}%"))
    };
    let gib = |bytes| bytes as f64 / (1_u64 << 30) as f64;
    let memory = activity
        .memory_available_bytes
        .zip(activity.memory_total_bytes)
        .and_then(|(available, total)| {
            let used = total.checked_sub(available)?;
            Some(format!("{:.1} / {:.1} GiB used", gib(used), gib(total)))
        });
    let battery = match (
        activity.battery_present,
        activity.battery_percent,
        activity.power_source,
    ) {
        (Some(false), _, _) => "No battery".into(),
        (_, Some(charge), Some("ac")) => format!("{charge}% · Plugged in"),
        (_, Some(charge), _) => format!("{charge}%"),
        (_, None, _) => "Unavailable".into(),
    };
    let minutes = activity.uptime_seconds / 60;
    let uptime = if minutes >= 1440 {
        format!("{}d {}h", minutes / 1440, minutes % 1440 / 60)
    } else {
        format!("{}h {}m", minutes / 60, minutes % 60)
    };
    [
        percentage(activity.cpu_percent),
        percentage(activity.gpu_percent),
        memory.unwrap_or_else(|| "Unavailable".into()),
        activity.volume_free_bytes.map_or_else(
            || "Unavailable".into(),
            |bytes| format!("{:.1} GiB", gib(bytes)),
        ),
        battery,
        uptime,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_readings_distinguish_unavailable_and_zero() {
        let gib = 1 << 30;
        let activity = QuickActivity {
            cpu_percent: Some(0.0),
            gpu_percent: None,
            memory_available_bytes: Some(9 * gib),
            memory_total_bytes: Some(12 * gib),
            volume_free_bytes: Some(gib / 2),
            battery_percent: None,
            battery_present: Some(false),
            power_source: Some("ac"),
            uptime_seconds: 93_600,
        };
        assert_eq!(
            values(&activity),
            [
                "0%",
                "Unavailable",
                "3.0 / 12.0 GiB used",
                "0.5 GiB",
                "No battery",
                "1d 2h"
            ]
        );
    }
}
