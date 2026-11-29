use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ACCESSDENIED, VARIANT_BOOL, VARIANT_FALSE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED,
    CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::TaskScheduler::{
    IRegisteredTask, ITaskFolder, ITaskService, TASK_ENUM_HIDDEN, TASK_TRIGGER_LOGON,
    TASK_TRIGGER_TYPE2, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, PCWSTR, w};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND,
    ERROR_SUCCESS,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    REG_EXPAND_SZ, REG_SAM_FLAGS, REG_SZ, RegCloseKey, RegEnumValueW, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows_sys::Win32::System::SystemInformation::{
    IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_IA64,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_Startup, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
    ShellExecuteW,
};
use windows_sys::core::GUID;

use super::{
    StartupCoverage, StartupCoverageStatus, StartupEntry, StartupEvidence, StartupSnapshot,
    StartupSource, StartupState,
};
use crate::dashboard::{processes::current_session_images, read_probe, start_probe};

const DEADLINE: Duration = Duration::from_secs(4);
const ENTRY_LIMIT: usize = 256;
const NAME_LIMIT: usize = 256;
const TASK_FOLDER_LIMIT: usize = 512;
const TASK_LIMIT: i32 = 4_096;
const TASK_TRIGGER_LIMIT: i32 = 48;
const READ_LIMIT: &str = "The scan reached its read limit.";
const READ_DEADLINE: &str = "The source did not finish within the refresh deadline.";
const ACCESS_DENIED: &str = "Windows denied access to this account.";
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_ONCE_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce");
const REGISTRY_SOURCES: [StartupSource; 6] = [
    StartupSource::RegistryUserRun,
    StartupSource::RegistryUserRunOnce,
    StartupSource::RegistryMachineRun,
    StartupSource::RegistryMachineRunOnce,
    StartupSource::RegistryMachineRun32,
    StartupSource::RegistryMachineRunOnce32,
];

static REGISTRY_ACTIVE: AtomicBool = AtomicBool::new(false);
static USER_FOLDER_ACTIVE: AtomicBool = AtomicBool::new(false);
static COMMON_FOLDER_ACTIVE: AtomicBool = AtomicBool::new(false);
static SCHEDULED_TASKS_ACTIVE: AtomicBool = AtomicBool::new(false);
static PROCESS_IMAGES_ACTIVE: AtomicBool = AtomicBool::new(false);

struct SourceRead {
    entries: Vec<(StartupEntry, Option<OsString>)>,
    coverage: StartupCoverage,
    id_counts: HashMap<u64, usize>,
}

impl SourceRead {
    fn new(
        source: StartupSource,
        status: StartupCoverageStatus,
        detail: Option<&'static str>,
    ) -> Self {
        Self {
            entries: Vec::new(),
            coverage: StartupCoverage {
                source,
                status,
                detail,
            },
            id_counts: HashMap::new(),
        }
    }

    fn available(source: StartupSource) -> Self {
        Self::new(source, StartupCoverageStatus::Available, None)
    }

    fn unavailable(source: StartupSource, detail: &'static str) -> Self {
        Self::new(source, StartupCoverageStatus::Unavailable, Some(detail))
    }

    fn mark_partial(&mut self, detail: &'static str) {
        if self.coverage.status == StartupCoverageStatus::Available {
            self.coverage.status = StartupCoverageStatus::Partial;
            self.coverage.detail = Some(detail);
        }
    }

    fn add(
        &mut self,
        name: &str,
        identity: impl Hash,
        state: StartupState,
        executable: Option<OsString>,
    ) {
        if self.entries.len() == ENTRY_LIMIT {
            self.mark_partial(READ_LIMIT);
            return;
        }
        let mut hash = DefaultHasher::new();
        identity.hash(&mut hash);
        let hash = hash.finish();
        let count = self.id_counts.entry(hash).or_default();
        let id = format!("{:?}:{hash:016x}:{count}", self.coverage.source);
        *count += 1;
        self.entries.push((
            StartupEntry {
                id,
                name: truncate_name(name),
                source: self.coverage.source,
                state,
                evidence: StartupEvidence::ConfigurationOnly,
            },
            executable,
        ));
    }
}

fn truncate_name(name: &str) -> String {
    const ELLIPSIS: &str = "…";
    if name.len() > NAME_LIMIT {
        let end = name.floor_char_boundary(NAME_LIMIT - ELLIPSIS.len());
        format!("{}{ELLIPSIS}", &name[..end])
    } else {
        name.into()
    }
}

pub(super) fn read() -> StartupSnapshot {
    let deadline = Instant::now() + DEADLINE;
    let registry = start_probe(&REGISTRY_ACTIVE, read_registry);
    let user_folder = start_probe(&USER_FOLDER_ACTIVE, || {
        read_folder(StartupSource::StartupUserFolder, &FOLDERID_Startup)
    });
    let common_folder = start_probe(&COMMON_FOLDER_ACTIVE, || {
        read_folder(StartupSource::StartupCommonFolder, &FOLDERID_CommonStartup)
    });
    let scheduled = start_probe(&SCHEDULED_TASKS_ACTIVE, read_scheduled_tasks);
    let process_images = start_probe(&PROCESS_IMAGES_ACTIVE, current_session_images);
    let mut source_reads = read_probe(registry, deadline)
        .unwrap_or_else(|| {
            REGISTRY_SOURCES.map(|source| SourceRead::unavailable(source, READ_DEADLINE))
        })
        .into_iter()
        .collect::<Vec<_>>();
    source_reads.extend([
        read_probe(user_folder, deadline).unwrap_or_else(|| {
            SourceRead::unavailable(StartupSource::StartupUserFolder, READ_DEADLINE)
        }),
        read_probe(common_folder, deadline).unwrap_or_else(|| {
            SourceRead::unavailable(StartupSource::StartupCommonFolder, READ_DEADLINE)
        }),
        read_probe(scheduled, deadline).unwrap_or_else(|| {
            SourceRead::unavailable(StartupSource::ScheduledLogonTasks, READ_DEADLINE)
        }),
    ]);

    let (images, attribution) = match read_probe(process_images, deadline) {
        Some(Ok((images, false))) => (images, StartupCoverageStatus::Available),
        Some(Ok((images, true))) => (images, StartupCoverageStatus::Partial),
        _ => (HashSet::new(), StartupCoverageStatus::Unavailable),
    };
    let mut snapshot = StartupSnapshot {
        entries: Vec::new(),
        coverage: Vec::new(),
        attribution,
    };
    for mut source in source_reads {
        source.entries.sort_unstable_by(|(left, _), (right, _)| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.id.cmp(&right.id))
        });
        snapshot
            .entries
            .extend(source.entries.into_iter().map(|(mut entry, executable)| {
                entry.evidence = executable_evidence(executable.as_deref(), &images);
                entry
            }));
        snapshot.coverage.push(source.coverage);
    }
    snapshot
}

fn executable_evidence(executable: Option<&OsStr>, images: &HashSet<OsString>) -> StartupEvidence {
    // The full native spelling avoids conflating files in case-sensitive directories
    // or touching a remote path to resolve aliases.
    if executable.is_some_and(|path| images.contains(path)) {
        StartupEvidence::RunningExecutableMatch
    } else {
        StartupEvidence::ConfigurationOnly
    }
}

pub(super) fn open_startup_settings() -> io::Result<()> {
    std::thread::Builder::new()
        .spawn(open_settings_on_sta)?
        .join()
        .map_err(|_| io::Error::other("Windows Startup Apps settings launcher stopped"))?
}

fn open_settings_on_sta() -> io::Result<()> {
    // SAFETY: This fresh thread owns its apartment. All strings are static and NUL-terminated.
    let result = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(io::Error::other)?;
        let _apartment = ComApartment;
        ShellExecuteW(
            null_mut(),
            w!("open").as_ptr(),
            w!("ms-settings:startupapps").as_ptr(),
            null(),
            null(),
            1,
        )
    };
    if result as isize <= 32 {
        return Err(io::Error::other(
            "Could not open Windows Startup Apps settings",
        ));
    }
    Ok(())
}

fn read_registry() -> [SourceRead; 6] {
    let (mut process, mut native) = (0, 0);
    // SAFETY: The pseudo-handle is valid and both architecture outputs are writable.
    unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) };
    let has_wow64 = cfg!(target_pointer_width = "64")
        || matches!(
            native,
            IMAGE_FILE_MACHINE_AMD64 | IMAGE_FILE_MACHINE_ARM64 | IMAGE_FILE_MACHINE_IA64
        );
    let native_view = if has_wow64 { KEY_WOW64_64KEY } else { 0 };
    REGISTRY_SOURCES.map(|source| {
        use StartupSource::*;
        let (root, path, view) = match source {
            RegistryUserRun => (HKEY_CURRENT_USER, RUN_KEY, 0),
            RegistryUserRunOnce => (HKEY_CURRENT_USER, RUN_ONCE_KEY, 0),
            RegistryMachineRun => (HKEY_LOCAL_MACHINE, RUN_KEY, native_view),
            RegistryMachineRunOnce => (HKEY_LOCAL_MACHINE, RUN_ONCE_KEY, native_view),
            RegistryMachineRun32 if has_wow64 => (HKEY_LOCAL_MACHINE, RUN_KEY, KEY_WOW64_32KEY),
            RegistryMachineRunOnce32 if has_wow64 => {
                (HKEY_LOCAL_MACHINE, RUN_ONCE_KEY, KEY_WOW64_32KEY)
            }
            _ => {
                return SourceRead::new(
                    source,
                    StartupCoverageStatus::Unsupported,
                    Some("This Windows installation has no separate 32-bit registry view."),
                );
            }
        };
        read_run_key(source, root, path, view)
    })
}

struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        // SAFETY: The handle is owned by this guard and has not been closed.
        unsafe { RegCloseKey(self.0) };
    }
}

fn read_run_key(
    source: StartupSource,
    root: HKEY,
    path: PCWSTR,
    view: REG_SAM_FLAGS,
) -> SourceRead {
    let mut handle = null_mut();
    // SAFETY: The predefined root and static path are valid, and handle is writable.
    let result =
        unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_QUERY_VALUE | view, &mut handle) };
    let key = match result {
        ERROR_SUCCESS => RegistryKey(handle),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return SourceRead::available(source),
        ERROR_ACCESS_DENIED => return SourceRead::unavailable(source, ACCESS_DENIED),
        _ => return SourceRead::unavailable(source, "Windows could not open the registry source."),
    };
    let mut read = SourceRead::available(source);
    // Windows registry value names can be up to 16,383 UTF-16 code units.
    let mut name = vec![0; 16_384];
    for index in 0..=ENTRY_LIMIT as u32 {
        let mut name_len = name.len() as u32;
        let mut value_type = 0;
        // SAFETY: All non-null outputs are writable. The command data outputs are null.
        let result = unsafe {
            RegEnumValueW(
                key.0,
                index,
                name.as_mut_ptr(),
                &mut name_len,
                null(),
                &mut value_type,
                null_mut(),
                null_mut(),
            )
        };
        match result {
            ERROR_NO_MORE_ITEMS => break,
            ERROR_SUCCESS if index == ENTRY_LIMIT as u32 => read.mark_partial(READ_LIMIT),
            ERROR_SUCCESS if matches!(value_type, REG_SZ | REG_EXPAND_SZ) => {
                let identity = &name[..name_len as usize];
                let display_name = String::from_utf16_lossy(identity);
                let display_name = if display_name.is_empty() {
                    "(Default)"
                } else {
                    &display_name
                };
                let executable = read_run_executable(&key, identity);
                read.add(display_name, identity, StartupState::Configured, executable);
            }
            ERROR_SUCCESS => (),
            ERROR_ACCESS_DENIED => {
                read.mark_partial(ACCESS_DENIED);
                break;
            }
            _ => {
                read.mark_partial("Windows could not enumerate all registry values.");
                break;
            }
        }
    }
    read
}

fn read_run_executable(key: &RegistryKey, name: &[u16]) -> Option<OsString> {
    let name: Vec<_> = name.iter().copied().chain([0]).collect();
    let mut data = [0u16; 1024];
    let mut bytes = size_of_val(&data) as u32;
    let mut kind = 0;
    // SAFETY: The registry key and NUL-terminated name are valid, and the data
    // and length outputs point to the advertised writable storage.
    let result = unsafe {
        RegQueryValueExW(
            key.0,
            name.as_ptr(),
            null(),
            &mut kind,
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if result != ERROR_SUCCESS
        || !matches!(kind, REG_SZ | REG_EXPAND_SZ)
        || !bytes.is_multiple_of(2)
    {
        return None;
    }
    let command = data.get(..bytes as usize / 2)?.strip_suffix(&[0])?;
    let command = String::from_utf16(command).ok()?;
    run_executable(&command)
}

fn run_executable(command: &str) -> Option<OsString> {
    let command = command.trim_matches([' ', '\t']);
    if command.chars().any(|ch| ch.is_control() && ch != '\t') {
        return None;
    }
    let executable = if let Some(quoted) = command.strip_prefix('"') {
        let (path, rest) = quoted.split_once('"')?;
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            return None;
        }
        path
    } else {
        // An unquoted path with spaces is ambiguous in Windows command lines.
        if command.contains([' ', '\t']) {
            return None;
        }
        command
    };
    explicit_executable(executable)
}

fn explicit_executable(path: &str) -> Option<OsString> {
    let (drive, tail) = path.split_at_checked(3)?;
    let drive = drive.as_bytes();
    if !drive[0].is_ascii_alphabetic()
        || &drive[1..] != b":\\"
        || tail.contains(['/', ':', '*', '?', '"', '<', '>', '|', '%'])
        || tail.chars().any(char::is_control)
        || tail
            .split('\\')
            .any(|part| part.is_empty() || part.ends_with(['.', ' ']))
    {
        return None;
    }
    let name = Path::new(path).file_stem()?.to_str()?;
    let extension = Path::new(path).extension()?.to_str()?;
    (extension.eq_ignore_ascii_case("exe")
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "cmd"
                | "powershell"
                | "pwsh"
                | "wscript"
                | "cscript"
                | "rundll32"
                | "regsvr32"
                | "mshta"
        ))
    .then(|| OsString::from(path))
}

fn read_folder(source: StartupSource, id: &GUID) -> SourceRead {
    let entries = known_folder(id).and_then(|path| {
        check_local_folder(&path)?;
        fs::read_dir(path)
    });
    let mut read = SourceRead::available(source);
    let entries = match entries {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return read,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            return SourceRead::unavailable(source, ACCESS_DENIED);
        }
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
            return SourceRead::unavailable(
                source,
                "The Startup folder resolves through a network, virtual or redirected location.",
            );
        }
        Err(_) => {
            return SourceRead::unavailable(source, "Windows could not read the Startup folder.");
        }
    };
    for (index, entry) in entries.enumerate() {
        if index == ENTRY_LIMIT {
            read.mark_partial(READ_LIMIT);
            break;
        }
        match entry.and_then(|entry| Ok((entry.path(), entry.file_name(), entry.file_type()?))) {
            Ok((path, name, kind))
                if !kind.is_dir() && !name.eq_ignore_ascii_case("desktop.ini") =>
            {
                let executable = if kind.is_file() {
                    path.to_str().and_then(explicit_executable)
                } else {
                    None
                };
                read.add(
                    &name.to_string_lossy(),
                    &name,
                    StartupState::Configured,
                    executable,
                );
            }
            Ok(_) => (),
            Err(_) => read.mark_partial("Windows could not read every Startup folder entry."),
        }
    }
    read
}

fn known_folder(id: &GUID) -> io::Result<PathBuf> {
    let mut path = null_mut();
    // SAFETY: The ID and output pointer are valid. Windows owns the returned string until freed.
    unsafe {
        let result = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY as u32, null_mut(), &mut path);
        let owned = if result >= 0 && !path.is_null() {
            Ok(PathBuf::from(std::ffi::OsString::from_wide(
                PCWSTR(path).as_wide(),
            )))
        } else if result == E_ACCESSDENIED.0 {
            Err(io::ErrorKind::PermissionDenied.into())
        } else {
            Err(io::Error::other("Known folder unavailable"))
        };
        CoTaskMemFree(path.cast());
        owned
    }
}

fn check_local_folder(path: &Path) -> io::Result<()> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(io::ErrorKind::Unsupported.into());
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        || parts.next() != Some(Component::RootDir)
    {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let Some(root) = path.ancestors().last() else {
        return Err(io::ErrorKind::Unsupported.into());
    };
    let wide: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The drive root is a NUL-terminated UTF-16 string.
    if !matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, 2 | 3 | 6) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let mut current = root.to_path_buf();
    for component in parts {
        let Component::Normal(name) = component else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        current.push(name);
        if fs::symlink_metadata(&current)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::Unsupported.into());
        }
    }
    Ok(())
}

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: Balances this thread's successful CoInitializeEx call.
        unsafe { CoUninitialize() };
    }
}

fn read_scheduled_tasks() -> SourceRead {
    let source = StartupSource::ScheduledLogonTasks;
    // Reserve time to return observations that arrived before the refresh deadline.
    let deadline = Instant::now() + DEADLINE - Duration::from_millis(500);
    // SAFETY: This worker initializes COM and releases every interface before the apartment guard.
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return SourceRead::unavailable(
                source,
                "Windows could not initialize Task Scheduler access.",
            );
        }
        let _apartment = ComApartment;
        let root = (|| {
            let service: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            service.GetFolder(&BSTR::from("\\"))
        })();
        match root {
            Ok(folder) => scan_tasks(folder, deadline),
            Err(error) if error.code() == E_ACCESSDENIED => {
                SourceRead::unavailable(source, ACCESS_DENIED)
            }
            Err(_) => {
                SourceRead::unavailable(source, "Windows Task Scheduler could not be queried.")
            }
        }
    }
}

fn scan_tasks(root: ITaskFolder, deadline: Instant) -> SourceRead {
    let mut read = SourceRead::available(StartupSource::ScheduledLogonTasks);
    read.coverage.detail = Some("Includes task definitions visible to this account.");
    let mut folders = vec![root];
    let mut folder_budget = TASK_FOLDER_LIMIT - 1;
    let mut task_budget = TASK_LIMIT;

    // SAFETY: All interfaces originate on this initialized COM thread.
    unsafe {
        'scan: while let Some(folder) = folders.pop() {
            if Instant::now() >= deadline {
                read.mark_partial(READ_DEADLINE);
                break;
            }
            let tasks = folder
                .GetTasks(TASK_ENUM_HIDDEN.0)
                .and_then(|tasks| Ok((tasks.Count()?, tasks)));
            match tasks {
                Ok((count, tasks)) => {
                    if count > task_budget {
                        read.mark_partial(READ_LIMIT);
                    }
                    for index in 1..=count.min(task_budget) {
                        if Instant::now() >= deadline {
                            read.mark_partial(READ_DEADLINE);
                            break 'scan;
                        }
                        task_budget -= 1;
                        match tasks
                            .get_Item(&VARIANT::from(index))
                            .and_then(|task| read_task(&task, &mut read))
                        {
                            Ok(()) => (),
                            Err(error) => read.mark_partial(task_error(&error)),
                        }
                    }
                }
                Err(error) => read.mark_partial(task_error(&error)),
            }
            let children = folder
                .GetFolders(0)
                .and_then(|children| Ok((children.Count()? as usize, children)));
            match children {
                Ok((count, children)) => {
                    if count > folder_budget {
                        read.mark_partial(READ_LIMIT);
                    }
                    for index in (1..=count.min(folder_budget)).rev() {
                        if Instant::now() >= deadline {
                            read.mark_partial(READ_DEADLINE);
                            break 'scan;
                        }
                        folder_budget -= 1;
                        match children.get_Item(&VARIANT::from(index as i32)) {
                            Ok(folder) => folders.push(folder),
                            Err(error) => read.mark_partial(task_error(&error)),
                        }
                    }
                }
                Err(error) => read.mark_partial(task_error(&error)),
            }
        }
    }
    read
}

fn task_error(error: &windows::core::Error) -> &'static str {
    if error.code() == E_ACCESSDENIED {
        "Some task definitions are inaccessible to this account."
    } else {
        "Windows could not read every task definition."
    }
}

fn read_task(task: &IRegisteredTask, read: &mut SourceRead) -> windows::core::Result<()> {
    // SAFETY: The task and all derived interfaces stay on the initialized COM thread.
    unsafe {
        let triggers = task.Definition()?.Triggers()?;
        let mut count = 0;
        triggers.Count(&mut count)?;
        let mut complete = count <= TASK_TRIGGER_LIMIT;
        if !complete {
            read.mark_partial(READ_LIMIT);
        }
        let mut has_logon_trigger = false;
        let mut enabled_logon_trigger = false;
        for index in 1..=count.min(TASK_TRIGGER_LIMIT) {
            let trigger = triggers.get_Item(index).and_then(|trigger| {
                let mut kind = TASK_TRIGGER_TYPE2::default();
                trigger.Type(&mut kind)?;
                Ok((kind, trigger))
            });
            match trigger {
                Ok((kind, trigger)) if kind == TASK_TRIGGER_LOGON => {
                    has_logon_trigger = true;
                    let mut enabled = VARIANT_BOOL::default();
                    match trigger.Enabled(&mut enabled) {
                        Ok(()) if enabled != VARIANT_FALSE => {
                            enabled_logon_trigger = true;
                            break;
                        }
                        Ok(()) => (),
                        Err(error) => {
                            complete = false;
                            read.mark_partial(task_error(&error));
                        }
                    }
                }
                Ok(_) => (),
                Err(error) => {
                    complete = false;
                    read.mark_partial(task_error(&error));
                }
            }
        }
        if has_logon_trigger {
            let state = match task.Enabled() {
                Ok(value) if value == VARIANT_FALSE => StartupState::Disabled,
                Ok(_) if enabled_logon_trigger => StartupState::Enabled,
                Ok(_) if complete => StartupState::Disabled,
                Ok(_) => StartupState::Unknown,
                Err(error) => {
                    read.mark_partial(task_error(&error));
                    StartupState::Unknown
                }
            };
            let identity = task.Path()?;
            let name = task.Name()?.to_string();
            read.add(&name, &*identity, state, None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_commands_keep_only_explicit_executable_paths() {
        let path = r"C:\Program Files\Example\Example.exe";
        assert_eq!(
            run_executable(&format!(r#""{path}" --background"#)),
            Some(OsString::from(path))
        );
        assert_eq!(
            run_executable(r"D:\Example\Example.exe"),
            Some(OsString::from(r"D:\Example\Example.exe"))
        );
        for command in [
            r"C:\Program Files\Example\Example.exe --background",
            r"C:\Example.exe --background",
            r#""C:\Example.exe"argument"#,
            r#""%LOCALAPPDATA%\Example.exe""#,
            r"Example.exe",
            r"C:Example.exe",
            r"\\server\share\Example.exe",
            r"C:\Apps\..\Example.exe",
            r"C:\Windows\System32\cmd.exe",
            r"C:\Startup\Example.lnk",
        ] {
            assert_eq!(run_executable(command), None, "{command}");
        }
    }

    #[test]
    fn executable_matching_uses_full_native_spelling() {
        let images = HashSet::from([OsString::from(r"C:\Apps\Example.exe")]);
        for path in [r"C:\Other\Example.exe", r"C:\Apps\example.exe"] {
            let executable = explicit_executable(path).unwrap();
            assert_eq!(
                executable_evidence(Some(&executable), &images),
                StartupEvidence::ConfigurationOnly
            );
        }
        assert_eq!(
            executable_evidence(
                explicit_executable(r"C:\Apps\Example.exe").as_deref(),
                &images
            ),
            StartupEvidence::RunningExecutableMatch
        );
        assert_eq!(
            executable_evidence(None, &images),
            StartupEvidence::ConfigurationOnly
        );
    }

    #[test]
    fn long_unicode_names_are_bounded_and_keep_distinct_row_ids() {
        let mut source = SourceRead::available(StartupSource::RegistryUserRun);
        let prefix = "😀".repeat(NAME_LIMIT);
        for label in [format!("{prefix} one"), format!("{prefix} two")] {
            source.add(&label, &label, StartupState::Configured, None);
        }
        let [(first, _), (second, _)] = source.entries.as_slice() else {
            panic!("expected two configured entries");
        };
        assert_eq!(first.name, second.name);
        assert!(first.name.len() <= NAME_LIMIT);
        assert_ne!(first.id, second.id);
    }

    #[test]
    #[ignore = "reads startup configuration from the running Windows installation"]
    fn native_startup_returns_source_coverage() -> io::Result<()> {
        let snapshot = super::super::read_startup()?;
        for (source, coverage) in super::super::WINDOWS_SOURCES
            .into_iter()
            .zip(&snapshot.coverage)
        {
            assert_eq!(source, coverage.source);
        }
        assert_eq!(snapshot.coverage.len(), super::super::WINDOWS_SOURCES.len());
        for coverage in &snapshot.coverage {
            eprintln!("{:?} {:?}", coverage.source, coverage.status);
        }
        let running_matches = snapshot
            .entries
            .iter()
            .filter(|entry| entry.evidence == StartupEvidence::RunningExecutableMatch)
            .count();
        eprintln!(
            "Process evidence {:?}, {running_matches} configured matches",
            snapshot.attribution
        );
        assert!(
            snapshot
                .coverage
                .iter()
                .any(|source| source.status == StartupCoverageStatus::Available)
        );
        assert_ne!(snapshot.attribution, StartupCoverageStatus::Unsupported);
        Ok(())
    }
}
