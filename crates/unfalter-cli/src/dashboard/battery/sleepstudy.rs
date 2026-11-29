use std::io;
use std::path::Path;

use serde::Serialize;

/// Outcome of the desktop SleepStudy command.
#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub enum SleepStudySave {
    Saved { file_name: String },
    Cancelled,
    Unsupported,
    AdministratorRequired,
}

/// Check whether this machine and the current process can run SleepStudy.
#[cfg(windows)]
pub fn sleepstudy_availability() -> io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::{from_mut, null_mut};

    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows_sys::Win32::System::Power::{GetPwrCapabilities, SYSTEM_POWER_CAPABILITIES};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut capabilities = SYSTEM_POWER_CAPABILITIES::default();
    // SAFETY: capabilities is a writable structure with the layout required by Windows.
    if !unsafe { GetPwrCapabilities(&mut capabilities) } {
        return Err(io::Error::last_os_error());
    }
    if !capabilities.AoAc {
        return Err(io::ErrorKind::Unsupported.into());
    }

    let mut token = null_mut();
    // SAFETY: the process pseudo-handle is valid and token is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Windows returned an owned token handle on success.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0;
    // SAFETY: the token is live and the outputs are writable with the given sizes.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            from_mut(&mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if elevation.TokenIsElevated == 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

/// Check whether this machine and the current process can run SleepStudy.
#[cfg(not(windows))]
pub fn sleepstudy_availability() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Save a Windows-generated SleepStudy report without replacing an existing file.
#[cfg(windows)]
pub fn save_sleepstudy(path: &Path) -> io::Result<()> {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io::Read;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    const MAX_REPORT_BYTES: u64 = 32 * 1024 * 1024;

    sleepstudy_availability()?;
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("html"))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut system_directory = [0u16; 260];
    // SAFETY: the buffer is writable for the given number of UTF-16 code units.
    let length = unsafe {
        GetSystemDirectoryW(system_directory.as_mut_ptr(), system_directory.len() as u32)
    } as usize;
    if length == 0 || length >= system_directory.len() {
        return Err(io::Error::other(
            "Cannot locate the Windows system directory",
        ));
    }
    let powercfg = std::path::PathBuf::from(OsString::from_wide(&system_directory[..length]))
        .join("powercfg.exe");
    if !powercfg.is_absolute() {
        return Err(io::ErrorKind::InvalidData.into());
    }

    let temp = tempfile::tempdir()?;
    let generated = temp.path().join("sleepstudy.html");
    let mut child = Command::new(powercfg)
        .args(["/sleepstudy", "/output"])
        .arg(&generated)
        .current_dir(temp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let result = match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err(io::Error::other("Windows could not generate SleepStudy")),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Ok(None) => Err(io::ErrorKind::TimedOut.into()),
            Err(error) => Err(error),
        };
        let _ = child.kill();
        let _ = child.wait();
        return result;
    }
    let report = File::open(generated)?;
    crate::report::save_report(path, |output| {
        let size = io::copy(&mut report.take(MAX_REPORT_BYTES + 1), output)?;
        if size == 0 || size > MAX_REPORT_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    })
}

/// Save a Windows-generated SleepStudy report without replacing an existing file.
#[cfg(not(windows))]
pub fn save_sleepstudy(_path: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
