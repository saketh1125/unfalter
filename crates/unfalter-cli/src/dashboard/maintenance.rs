use std::io;

use super::linux_health::LinuxFilesystem;
use serde::Serialize;

/// Native storage tools available to the current user.
#[derive(Default, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct StorageMaintenance {
    pub platform: &'static str,
    pub utility_available: bool,
    pub trim_schedule: Option<String>,
    pub root_filesystem: Option<LinuxFilesystem>,
}

pub(super) fn read() -> StorageMaintenance {
    StorageMaintenance {
        platform: std::env::consts::OS,
        utility_available: utility_path().is_ok_and(|path| path.is_file()),
        trim_schedule: trim_schedule(),
        #[cfg(target_os = "linux")]
        root_filesystem: super::linux_health::root_filesystem(),
        #[cfg(not(target_os = "linux"))]
        root_filesystem: None,
    }
}

/// Open the native drive utility so the OS can handle the target and any permissions.
pub fn open_drive_utility() -> io::Result<()> {
    open(utility_path()?)
}

#[cfg(windows)]
fn utility_path() -> io::Result<std::path::PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buffer = [0u16; 260];
    // SAFETY: the buffer is writable for the given number of UTF-16 units.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length >= buffer.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let path = std::path::PathBuf::from(OsString::from_wide(&buffer[..length])).join("dfrgui.exe");
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(path)
}

#[cfg(windows)]
fn open(path: std::path::PathBuf) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;

    let verb = [b'o' as u16, b'p' as u16, b'e' as u16, b'n' as u16, 0];
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: both strings are NUL-terminated and the remaining pointers may be null.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            null(),
            null(),
            1,
        )
    };
    if result as isize <= 32 {
        return Err(io::Error::other("Could not open Windows Optimize Drives"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn utility_path() -> io::Result<std::path::PathBuf> {
    let path = std::path::PathBuf::from("/usr/bin/gnome-disks");
    if !path.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(path)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn utility_path() -> io::Result<std::path::PathBuf> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
fn open(path: std::path::PathBuf) -> io::Result<()> {
    let mut child = std::process::Command::new(path).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn trim_schedule() -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn trim_schedule() -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut child = Command::new("/usr/bin/systemctl")
        .args([
            "show",
            "--no-pager",
            "--property=LoadState",
            "--property=ActiveState",
            "--property=UnitFileState",
            "fstrim.timer",
        ])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(750);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut output = String::new();
    child
        .stdout
        .take()?
        .take(1024)
        .read_to_string(&mut output)
        .ok()?;
    if output.lines().any(|line| line == "LoadState=not-found") {
        return Some("not installed".into());
    }
    let state = output
        .lines()
        .find_map(|line| line.strip_prefix("ActiveState="))?;
    let setting = output
        .lines()
        .find_map(|line| line.strip_prefix("UnitFileState="))
        .unwrap_or("");
    Some(if setting.is_empty() {
        state.into()
    } else {
        format!("{state} · {setting}")
    })
}
