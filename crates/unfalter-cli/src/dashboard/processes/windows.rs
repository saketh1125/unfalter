use std::collections::{HashMap, HashSet};
use std::ffi::{OsString, c_void};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    ERROR_NO_MORE_FILES, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, IsValidSid, TOKEN_QUERY, TOKEN_USER, TokenElevation,
    TokenSessionId, TokenUser,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, IsProcessCritical, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use super::{MAX_PROCESSES, ProcessEntry, changed, protected, review};

pub(super) const SOURCE: &str = "Windows process working sets";

struct Identity {
    started: u64,
    image: PathBuf,
}

impl Identity {
    fn key(&self) -> String {
        format!("{:016x}:{}", self.started, self.image.to_string_lossy())
    }
}

struct Owner {
    user: Vec<u8>,
    session: u32,
    elevated: bool,
}

impl Owner {
    fn permits(&self, target: &Self) -> bool {
        !self.elevated
            && !target.elevated
            && self.session != 0
            && self.session == target.session
            && self.user == target.user
    }
}

/// Collect executable paths with an observed account and interactive session match.
pub(in crate::dashboard) fn current_session_images() -> io::Result<(HashSet<OsString>, bool)> {
    // SAFETY: The current-process pseudohandle is valid for the duration of this call.
    let owner = read_owner(unsafe { GetCurrentProcess() })
        .filter(|owner| owner.session != 0)
        .ok_or(io::ErrorKind::PermissionDenied)?;
    let entries = enumerate()?;
    let mut partial = entries.len() > MAX_PROCESSES;
    let mut images = HashSet::new();
    for entry in entries.iter().take(MAX_PROCESSES) {
        if entry.th32ProcessID <= 4 {
            continue;
        }
        let Some(process) = open(
            entry.th32ProcessID,
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
        ) else {
            partial = true;
            continue;
        };
        let handle = process.as_raw_handle();
        let Some(target) = read_owner(handle) else {
            partial = true;
            continue;
        };
        if target.session != owner.session || target.user != owner.user {
            continue;
        }
        let identity = read_identity(handle);
        // SAFETY: This live handle includes PROCESS_SYNCHRONIZE. Zero means a nonblocking poll.
        match (unsafe { WaitForSingleObject(handle, 0) }, identity) {
            (WAIT_TIMEOUT, Some(identity)) => {
                images.insert(identity.image.into_os_string());
            }
            (WAIT_OBJECT_0, _) => (),
            _ => partial = true,
        }
    }
    Ok((images, partial))
}

struct Roots {
    local: Option<PathBuf>,
    programs: [Option<PathBuf>; 2],
}

impl Roots {
    fn read() -> Self {
        Self {
            local: known_folder(&FOLDERID_LocalAppData),
            programs: [
                known_folder(&FOLDERID_ProgramFiles),
                known_folder(&FOLDERID_ProgramFilesX86),
            ],
        }
    }

    fn known_app(&self, image: &Path) -> bool {
        // The final executable and installation layout must both match. User-provided paths
        // are never used to decide which process to stop.
        if !image.is_absolute()
            || image
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return false;
        }
        let image = image.to_string_lossy().to_ascii_lowercase();
        let program_app = self.programs.iter().flatten().any(|root| {
            let root = root.to_string_lossy().to_ascii_lowercase();
            let Some(relative) = image.strip_prefix(&format!("{root}\\")) else {
                return false;
            };
            if matches!(
                relative,
                "lm studio\\lm studio.exe"
                    | "spotify\\spotify.exe"
                    | "obs-studio\\bin\\64bit\\obs64.exe"
            ) {
                return true;
            }
            is_store_whatsapp(relative)
        });
        program_app
            || self.local.as_ref().is_some_and(|root| {
                let root = root.to_string_lossy().to_ascii_lowercase();
                image
                    .strip_prefix(&format!("{root}\\"))
                    .is_some_and(|relative| {
                        matches!(
                            relative,
                            "programs\\lm studio\\lm studio.exe" | "spotify\\spotify.exe"
                        )
                    })
            })
    }

    fn temporary(&self, image: &Path) -> bool {
        self.local.as_ref().is_some_and(|root| {
            let prefix = format!("{}\\temp\\", root.to_string_lossy().to_ascii_lowercase());
            image
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with(&prefix)
        })
    }
}

fn is_store_whatsapp(relative: &str) -> bool {
    let mut parts = relative.split('\\');
    parts.next() == Some("windowsapps")
        && parts.next().is_some_and(|part| {
            part.starts_with("5319275a.whatsappdesktop_") && part.ends_with("__cv1g1gvanyjgm")
        })
        && parts.next() == Some("whatsapp.exe")
        && parts.next().is_none()
}

pub(super) fn list() -> io::Result<Vec<ProcessEntry>> {
    let entries = enumerate()?;
    let ancestors = ancestor_ids(&entries);
    let roots = Roots::read();
    // SAFETY: The current-process pseudohandle is valid for the duration of this call.
    let owner = read_owner(unsafe { GetCurrentProcess() });
    Ok(entries
        .iter()
        .take(MAX_PROCESSES)
        .map(|entry| {
            let pid = entry.th32ProcessID;
            let end = entry
                .szExeFile
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(entry.szExeFile.len());
            let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION);
            let process_handle = process.as_ref().map(AsRawHandle::as_raw_handle);
            let identity = process_handle.and_then(read_identity);
            let known = identity
                .as_ref()
                .is_some_and(|id| roots.known_app(&id.image));
            let can_stop = known
                && !ancestors.contains(&pid)
                && pid > 4
                && process_handle.is_some_and(|handle| {
                    is_not_critical(handle)
                        && owner
                            .as_ref()
                            .zip(read_owner(handle))
                            .is_some_and(|(mine, target)| mine.permits(&target))
                });
            ProcessEntry {
                pid,
                parent_pid: (entry.th32ParentProcessID != 0).then_some(entry.th32ParentProcessID),
                identity: identity.as_ref().map(Identity::key).unwrap_or_default(),
                name: String::from_utf16_lossy(&entry.szExeFile[..end]),
                path: identity
                    .as_ref()
                    .map(|id| id.image.to_string_lossy().into_owned()),
                memory_bytes: process_handle.and_then(memory),
                review: review(
                    known,
                    identity
                        .as_ref()
                        .is_some_and(|id| roots.temporary(&id.image)),
                ),
                can_stop,
            }
        })
        .collect())
}

pub(super) fn stop(pid: u32, expected: &str) -> io::Result<()> {
    stop_with_policy(pid, expected, |image| Roots::read().known_app(image))
}

fn stop_with_policy(
    pid: u32,
    expected: &str,
    approved: impl FnOnce(&Path) -> bool,
) -> io::Result<()> {
    let entries = enumerate()?;
    if ancestor_ids(&entries).contains(&pid) {
        return Err(protected());
    }
    let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE)
        .ok_or_else(io::Error::last_os_error)?;
    let handle = process.as_raw_handle();
    let identity = read_identity(handle).ok_or_else(changed)?;
    if identity.key() != expected {
        return Err(changed());
    }
    // SAFETY: The current-process pseudohandle is valid for the duration of this call.
    let current = read_owner(unsafe { GetCurrentProcess() });
    if !approved(&identity.image)
        || !current
            .as_ref()
            .zip(read_owner(handle))
            .is_some_and(|(mine, target)| mine.permits(&target))
        || !is_not_critical(handle)
    {
        return Err(protected());
    }
    request_stop(handle)
}

fn request_stop(handle: HANDLE) -> io::Result<()> {
    // SAFETY: The caller keeps this handle open for the duration of the stop request.
    if unsafe { TerminateProcess(handle, 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn enumerate() -> io::Result<Vec<PROCESSENTRY32W>> {
    // SAFETY: Snapshots are obtained by passing the documented flags and process argument.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: A successful snapshot is uniquely owned and closed with CloseHandle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: The live snapshot and initialized entry have their documented layouts.
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut entries = vec![entry];
    // SAFETY: The live snapshot and initialized entry are valid throughout the loop.
    while unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } != 0 {
        entries.push(entry);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
        Ok(entries)
    } else {
        Err(error)
    }
}

fn ancestor_ids(entries: &[PROCESSENTRY32W]) -> Vec<u32> {
    let parents: HashMap<_, _> = entries
        .iter()
        .map(|entry| (entry.th32ProcessID, entry.th32ParentProcessID))
        .collect();
    let mut current = std::process::id();
    let mut ancestors = Vec::new();
    while current != 0 && !ancestors.contains(&current) {
        ancestors.push(current);
        current = parents.get(&current).copied().unwrap_or(0);
    }
    ancestors
}

fn open(pid: u32, rights: u32) -> Option<OwnedHandle> {
    // SAFETY: OpenProcess accepts a numeric PID and access mask, returning an owned handle.
    let handle = unsafe { OpenProcess(rights, 0, pid) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: A non-null successful process handle is uniquely owned.
    Some(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn read_identity(handle: HANDLE) -> Option<Identity> {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: The live process handle and four writable FILETIMEs satisfy GetProcessTimes.
    if unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let mut image = vec![0u16; 32_768];
    let mut length = image.len() as u32;
    // SAFETY: image is writable for its supplied UTF-16 capacity and length is writable.
    if unsafe { QueryFullProcessImageNameW(handle, 0, image.as_mut_ptr(), &mut length) } == 0 {
        return None;
    }
    Some(Identity {
        started: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
        image: PathBuf::from(OsString::from_wide(image.get(..length as usize)?)),
    })
}

fn memory(handle: HANDLE) -> Option<u64> {
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..Default::default()
    };
    // SAFETY: counters is writable for its advertised length and the process handle is live.
    (unsafe { K32GetProcessMemoryInfo(handle, &mut counters, size) } != 0)
        .then_some(counters.WorkingSetSize as u64)
}

fn is_not_critical(handle: HANDLE) -> bool {
    let mut critical = 0;
    // SAFETY: The process handle is live and critical is a writable BOOL.
    (unsafe { IsProcessCritical(handle, &mut critical) } != 0) && critical == 0
}

fn read_owner(handle: HANDLE) -> Option<Owner> {
    let mut token = null_mut();
    // SAFETY: The process handle is live and token is a writable output pointer.
    if unsafe { OpenProcessToken(handle, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    // SAFETY: The token handle is uniquely owned following OpenProcessToken.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let token = token.as_raw_handle();
    let mut required = 0;
    // SAFETY: A null, zero-length buffer asks for the required TOKEN_USER buffer size.
    unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut required) };
    if !(size_of::<TOKEN_USER>()..=4096).contains(&(required as usize)) {
        return None;
    }
    let mut buffer = vec![0usize; (required as usize).div_ceil(size_of::<usize>())];
    let mut written = 0;
    // SAFETY: The buffer is aligned and writable for required bytes.
    if unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            required,
            &mut written,
        )
    } == 0
    {
        return None;
    }
    // SAFETY: The successful call initialized TOKEN_USER and its SID points into the live buffer.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    if sid.is_null() {
        return None;
    }
    // SAFETY: sid is the buffer-backed SID supplied by Windows.
    let size = unsafe {
        if IsValidSid(sid) == 0 {
            return None;
        }
        GetLengthSid(sid) as usize
    };
    // SAFETY: The SID is valid and retained by the live buffer for size bytes.
    let user = unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), size) }.to_vec();
    Some(Owner {
        user,
        session: token_scalar(token, TokenSessionId)?,
        elevated: token_scalar(token, TokenElevation)? != 0,
    })
}

fn token_scalar(token: HANDLE, field: i32) -> Option<u32> {
    let (mut value, mut returned) = (0u32, 0u32);
    // SAFETY: Both allowed queries produce one DWORD, and the output buffer is writable.
    (unsafe {
        GetTokenInformation(
            token,
            field,
            (&mut value as *mut u32).cast::<c_void>(),
            4,
            &mut returned,
        )
    } != 0
        && returned == 4)
        .then_some(value)
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut path = null_mut();
    // SAFETY: Windows supplies the allocated NUL-terminated path for the known-folder ID.
    let result = unsafe { SHGetKnownFolderPath(id, 0, null_mut(), &mut path) };
    if path.is_null() {
        return None;
    }
    let owned = if result == 0 {
        let mut length = 0;
        // SAFETY: A successful SHGetKnownFolderPath returned a NUL-terminated UTF-16 path.
        unsafe {
            while *path.add(length) != 0 {
                length += 1;
            }
            Some(PathBuf::from(OsString::from_wide(
                std::slice::from_raw_parts(path, length),
            )))
        }
    } else {
        None
    };
    // SAFETY: SHGetKnownFolderPath transfers ownership of its COM allocation to the caller.
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(path.cast())) };
    owned
}

#[cfg(test)]
mod tests {
    use super::super::fixture::DisposableChild;
    use super::super::stop_process;
    use super::*;

    #[test]
    #[ignore = "requires a running interactive Windows session"]
    fn native_current_session_reports_own_running_image() -> io::Result<()> {
        // SAFETY: The current-process pseudohandle is valid for the duration of this call.
        let expected = read_identity(unsafe { GetCurrentProcess() }).ok_or_else(changed)?;
        let (images, _) = current_session_images()?;
        assert!(images.contains(expected.image.as_os_str()));
        Ok(())
    }

    #[test]
    fn native_stop_ends_only_the_disposable_child() -> io::Result<()> {
        let mut child = DisposableChild::launch()?;
        let mut bystander = DisposableChild::launch()?;
        let process = open(
            child.pid(),
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
        )
        .ok_or_else(io::Error::last_os_error)?;
        let identity = read_identity(process.as_raw_handle()).ok_or_else(changed)?;
        let denial = stop_process(child.pid(), &identity.key())
            .expect_err("The test harness is not an allowlisted app");
        assert_eq!(denial.kind(), io::ErrorKind::PermissionDenied);
        let exact_fixture = |path: &Path| path == identity.image;
        let stale = stop_with_policy(child.pid(), "stale", exact_fixture)
            .expect_err("A stale creation identity must not authorize a stop");
        assert_eq!(stale.kind(), io::ErrorKind::NotFound);
        assert!(child.is_running()?);
        // SAFETY: The current-process pseudohandle is valid for the duration of this call.
        let current = read_owner(unsafe { GetCurrentProcess() }).ok_or_else(protected)?;
        if current.permits(&current) {
            stop_with_policy(child.pid(), &identity.key(), exact_fixture)?;
        } else {
            let denied = stop_with_policy(child.pid(), &identity.key(), exact_fixture)
                .expect_err("The stop path requires a standard interactive caller");
            assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
            eprintln!("Caller is elevated or noninteractive. Testing only native delivery.");
            request_stop(process.as_raw_handle())?;
        }
        assert_eq!(child.wait()?.code(), Some(1));
        assert!(bystander.is_running()?);
        Ok(())
    }

    #[test]
    fn admission_checks_the_complete_executable_path() {
        let roots = Roots {
            local: Some(PathBuf::from(r"C:\Users\Test\AppData\Local")),
            programs: [Some(PathBuf::from(r"C:\Program Files")), None],
        };
        assert!(roots.known_app(Path::new(
            r"C:\Users\Test\AppData\Local\Programs\LM Studio\LM Studio.exe"
        )));
        assert!(roots.known_app(Path::new(r"C:\Program Files\WindowsApps\5319275A.WhatsAppDesktop_1_x64__cv1g1gvanyjgm\WhatsApp.exe")));
        assert!(!roots.known_app(Path::new(r"C:\Users\Test\AppData\Local\Temp\LM Studio.exe")));
        assert!(!roots.known_app(Path::new(
            r"C:\Program Files\WindowsApps\Microsoft.Security_1\WhatsApp.exe"
        )));
    }

    #[test]
    fn admission_excludes_another_user_another_session_and_elevation() {
        let owner = |user, session, elevated| Owner {
            user: vec![user],
            session,
            elevated,
        };
        let current = owner(1, 2, false);
        assert!(current.permits(&owner(1, 2, false)));
        assert!(!current.permits(&owner(2, 2, false)));
        assert!(!current.permits(&owner(1, 3, false)));
        assert!(!current.permits(&owner(1, 2, true)));
        assert!(!owner(1, 2, true).permits(&current));
        assert!(!owner(1, 0, false).permits(&owner(1, 0, false)));
    }
}
