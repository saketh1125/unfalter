use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{from_mut, null, null_mut};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, DELETE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, FileDispositionInfo,
    GetDriveTypeW, GetFileInformationByHandle, GetFileType, OPEN_EXISTING,
    SetFileInformationByHandle,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Shell::{FOLDERID_Profile, SHGetKnownFolderPath};

use super::{Stamp, valid_name};

// GetDriveTypeW's local fixed-volume result.
const DRIVE_FIXED: u32 = 3;

pub(super) fn profile() -> io::Result<PathBuf> {
    let mut token = null_mut();
    // SAFETY: token is writable and the process pseudo-handle remains valid.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken returned an owned non-null token.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0;
    // SAFETY: the token is live and both output pointers are valid with the given size.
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
    if elevation.TokenIsElevated != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Open Unfalter as a standard user to clean user caches.",
        ));
    }
    let mut path = null_mut();
    // SAFETY: the requested GUID and the output pointer remain valid during the call.
    let status = unsafe { SHGetKnownFolderPath(&FOLDERID_Profile, 0, null_mut(), &mut path) };
    if status < 0 || path.is_null() {
        return Err(io::Error::other(
            "Could not locate the current Windows profile.",
        ));
    }
    // SAFETY: SHGetKnownFolderPath returns a task-allocated NUL-terminated UTF-16 string.
    let result = unsafe {
        let mut length = 0;
        while *path.add(length) != 0 {
            length += 1;
        }
        let result = OsString::from_wide(std::slice::from_raw_parts(path, length));
        CoTaskMemFree(path.cast());
        PathBuf::from(result)
    };
    if result.components().count() <= 2 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(result)
}

pub(super) struct Directory {
    path: PathBuf,
    device: u32,
    ancestors: Vec<Arc<OwnedHandle>>,
}

impl Directory {
    pub(super) fn anchor(path: &Path) -> io::Result<Self> {
        let mut parts = path.components();
        let Some(Component::Prefix(prefix)) = parts.next() else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        if parts.next() != Some(Component::RootDir) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let drive = format!("{}:\\", char::from(letter));
        let drive_wide = wide(OsStr::new(&drive))?;
        // SAFETY: the drive string has a NUL terminator.
        if unsafe { GetDriveTypeW(drive_wide.as_ptr()) } != DRIVE_FIXED {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let root = PathBuf::from(format!("\\\\?\\{drive}"));
        let (handle, info) = directory_handle(&root)?;
        let mut current = Self {
            path: root,
            device: info.dwVolumeSerialNumber,
            ancestors: vec![Arc::new(handle)],
        };
        current.descend(parts)?;
        Ok(current)
    }

    pub(super) fn open_folder(&self, path: &Path) -> io::Result<Self> {
        let mut current = Self {
            path: self.path.clone(),
            device: self.device,
            ancestors: self.ancestors.clone(),
        };
        current.descend(path.components())?;
        Ok(current)
    }

    fn descend(&mut self, parts: std::path::Components<'_>) -> io::Result<()> {
        for part in parts {
            let Component::Normal(name) = part else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            if name.encode_wide().any(|unit| unit == u16::from(b':')) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            self.path.push(name);
            let (handle, info) = directory_handle(&self.path)?;
            if info.dwVolumeSerialNumber != self.device {
                return Err(io::ErrorKind::Unsupported.into());
            }
            self.ancestors.push(Arc::new(handle));
        }
        Ok(())
    }

    pub(super) fn visit_names(&self, mut visit: impl FnMut(&OsStr) -> bool) -> io::Result<()> {
        for entry in std::fs::read_dir(&self.path)? {
            let name = entry?.file_name();
            if valid_name(&name) && !visit(&name) {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn file_stamp(&self, name: &OsStr) -> io::Result<Option<Stamp>> {
        let path = self.child_path(name)?;
        let file = open(
            &path,
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )?;
        stamp(&file, self.device)
    }

    pub(super) fn remove(&self, name: &OsStr, expected: &Stamp) -> io::Result<bool> {
        let path = self.child_path(name)?;
        // Exclusive access skips open files and prevents the candidate being replaced or written
        // between revalidation and applying the disposition to this handle.
        let file = open(&path, FILE_READ_ATTRIBUTES | FILE_READ_DATA | DELETE, 0)?;
        if stamp(&file, self.device)?.as_ref() != Some(expected) {
            return Ok(false);
        }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: file is open with DELETE access and the buffer matches the information class.
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        drop(file);
        Ok(true)
    }

    fn child_path(&self, name: &OsStr) -> io::Result<PathBuf> {
        if !valid_name(name) || name.encode_wide().any(|unit| unit == u16::from(b':')) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(self.path.join(name))
    }
}

fn directory_handle(path: &Path) -> io::Result<(OwnedHandle, BY_HANDLE_FILE_INFORMATION)> {
    // Keep every directory handle open without sharing write or delete access.
    let handle = open(
        path,
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ,
    )?;
    let info = information(handle.as_raw_handle())?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok((handle, info))
}

fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut units: Vec<_> = value.encode_wide().collect();
    if units.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    units.push(0);
    Ok(units)
}

fn open(path: &Path, access: u32, share: u32) -> io::Result<OwnedHandle> {
    let path = wide(path.as_os_str())?;
    // SAFETY: path is NUL-terminated and the optional pointers are null.
    let result = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            share,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if result == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful CreateFileW result is an owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(result) })
}

fn information(handle: HANDLE) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: callers pass a live handle and info is a writable output structure.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn stamp(file: &OwnedHandle, device: u32) -> io::Result<Option<Stamp>> {
    let handle = file.as_raw_handle();
    let info = information(handle)?;
    // SAFETY: handle is borrowed from a live OwnedHandle.
    if unsafe { GetFileType(handle) } != FILE_TYPE_DISK
        || info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || info.dwVolumeSerialNumber != device
    {
        return Ok(None);
    }
    let packed = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    let ticks = packed(
        info.ftLastWriteTime.dwHighDateTime,
        info.ftLastWriteTime.dwLowDateTime,
    );
    let Some(utc_ticks) = ticks.checked_sub(116_444_736_000_000_000) else {
        return Ok(None);
    };
    let modified = UNIX_EPOCH
        + Duration::new(
            utc_ticks / 10_000_000,
            ((utc_ticks % 10_000_000) * 100) as u32,
        );
    Ok(Some(Stamp {
        device: u64::from(device),
        identity: packed(info.nFileIndexHigh, info.nFileIndexLow),
        modified,
        changed: None,
        bytes: packed(info.nFileSizeHigh, info.nFileSizeLow),
        links: u64::from(info.nNumberOfLinks),
    }))
}
