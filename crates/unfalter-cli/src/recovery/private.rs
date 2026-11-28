use std::ffi::{OsString, c_void};
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{addr_of, null_mut};

use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GENERIC_ALL, INVALID_HANDLE_VALUE,
    LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, EqualSid,
    GetAce, GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ALL_ACCESS,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_TYPE_DISK, GetFileInformationByHandle, GetFileType, OPEN_EXISTING,
    READ_CONTROL,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;
use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath};

struct LocalAllocation(*mut c_void);

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccessPolicy {
    Directory,
    File,
    Task,
}

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: The wrapped Win32 allocations all require LocalFree.
        unsafe { LocalFree(self.0) };
    }
}

pub(super) fn directory(owner: &str) -> io::Result<PathBuf> {
    // Validate before interpolating the SID into the security descriptor.
    let expected_owner = parse_sid(owner)?;
    let path = journal_path()?;
    create_directory(&path, owner)?;
    verify(&path, expected_owner.0, AccessPolicy::Directory)?;
    Ok(path)
}

pub(super) fn existing_directory(owner: &str) -> io::Result<Option<PathBuf>> {
    let expected_owner = parse_sid(owner)?;
    let path = journal_path()?;
    match verify(&path, expected_owner.0, AccessPolicy::Directory) {
        Ok(()) => Ok(Some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn journal_path() -> io::Result<PathBuf> {
    let path = local_app_data()?;
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    {
        return Err(unsafe_path("Local AppData is outside a local drive"));
    }
    let ancestors: Vec<_> = path.ancestors().filter(|path| path.has_root()).collect();
    for ancestor in ancestors.into_iter().rev() {
        let metadata = std::fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(unsafe_path("Local AppData contains a reparse point"));
        }
    }

    Ok(path.join("UnfalterRecoveryLab"))
}

fn create_directory(path: &Path, owner: &str) -> io::Result<()> {
    let security = parse_descriptor(&format!(
        "O:{owner}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{owner})"
    ))?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.0,
        bInheritHandle: 0,
    };
    let name = path_wide(path);
    // SAFETY: The name and security descriptor remain valid for the call.
    if unsafe { CreateDirectoryW(name.as_ptr(), &attributes) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(error);
        }
    }
    Ok(())
}

pub(super) fn verify_file(path: &Path, owner: &str) -> io::Result<()> {
    let expected_owner = parse_sid(owner)?;
    match verify(path, expected_owner.0, AccessPolicy::File) {
        Err(error) if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => Ok(()),
        result => result,
    }
}

pub(super) fn verify_task_access(sddl: &str, owner: &str) -> io::Result<()> {
    let owner = parse_sid(owner)?;
    let descriptor = parse_descriptor(sddl)?;
    verify_access(&descriptor, owner.0, AccessPolicy::Task)
}

fn local_app_data() -> io::Result<PathBuf> {
    let mut path = null_mut();
    // SAFETY: The folder id and output pointer are valid. Shell allocates the result.
    let result = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, null_mut(), &mut path) };
    if result < 0 || path.is_null() {
        // SAFETY: The shell result is either null or a CoTaskMem allocation.
        unsafe { CoTaskMemFree(path.cast()) };
        return Err(io::Error::other(format!(
            "Local AppData lookup failed (HRESULT {result:#010x})"
        )));
    }
    // SAFETY: A successful Shell result is NUL-terminated and remains live until freed.
    let name = unsafe {
        let len = (0..).take_while(|&index| *path.add(index) != 0).count();
        let name = OsString::from_wide(std::slice::from_raw_parts(path, len));
        CoTaskMemFree(path.cast());
        name
    };
    Ok(PathBuf::from(name))
}

fn parse_sid(value: &str) -> io::Result<LocalAllocation> {
    if !value.strip_prefix("S-1-").is_some_and(|tail| {
        tail.split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    }) {
        return Err(unsafe_path("Invalid journal owner SID"));
    }
    let value = wide(value);
    let mut sid = LocalAllocation(null_mut());
    // SAFETY: The input is NUL-terminated and the allocation belongs to `sid`.
    if unsafe { ConvertStringSidToSidW(value.as_ptr(), &mut sid.0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(sid)
}

fn parse_descriptor(value: &str) -> io::Result<LocalAllocation> {
    if value.contains('\0') {
        return Err(unsafe_path("Security descriptor contains a NUL character"));
    }
    let value = wide(value);
    let mut descriptor = LocalAllocation(null_mut());
    // SAFETY: The string is NUL-terminated and the descriptor output belongs to `descriptor`.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            value.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor.0,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(descriptor)
}

fn verify(path: &Path, expected_owner: PSID, policy: AccessPolicy) -> io::Result<()> {
    let name = path_wide(path);
    // SAFETY: The NUL-terminated path is live. Opening the reparse object prevents dereferencing it.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            READ_CONTROL | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: A successful CreateFileW returns a uniquely owned handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The owned handle and writable output remain live for the native calls.
    unsafe {
        if GetFileType(handle.as_raw_handle()) != FILE_TYPE_DISK {
            return Err(unsafe_path("Journal path is outside the disk filesystem"));
        }
        if GetFileInformationByHandle(handle.as_raw_handle(), &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let directory = policy == AccessPolicy::Directory;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
        || (!directory && info.nNumberOfLinks != 1)
    {
        return Err(unsafe_path("Journal path has an unsafe filesystem type"));
    }

    let mut descriptor = LocalAllocation(null_mut());
    // SAFETY: The handle and output pointer are valid. The descriptor is a LocalFree allocation.
    let status = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor.0,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    verify_access(&descriptor, expected_owner, policy)
}

fn verify_access(
    descriptor: &LocalAllocation,
    expected_owner: PSID,
    policy: AccessPolicy,
) -> io::Result<()> {
    let mut owner = null_mut();
    let mut dacl = null_mut();
    let mut present = 0;
    let mut defaulted = 0;
    let system = parse_sid("S-1-5-18")?;
    let administrators = (policy == AccessPolicy::Task)
        .then(|| parse_sid("S-1-5-32-544"))
        .transpose()?;
    // SAFETY: The descriptor and expected owner live for the call. Owner and DACL pointers borrow
    // the descriptor, and each variable-length ACE is checked before reading its SID.
    unsafe {
        if GetSecurityDescriptorOwner(descriptor.0, &mut owner, &mut defaulted) == 0
            || GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted) == 0
        {
            return Err(io::Error::last_os_error());
        }
        if owner.is_null() || present == 0 || dacl.is_null() || EqualSid(owner, expected_owner) == 0
        {
            return Err(unsafe_path(
                "Recovery object has an unsafe owner or missing DACL",
            ));
        }
        let mut control = 0;
        let mut revision = 0;
        if GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) == 0 {
            return Err(io::Error::last_os_error());
        }
        if policy == AccessPolicy::Directory && control & SE_DACL_PROTECTED == 0 {
            return Err(unsafe_path("Journal directory DACL permits inheritance"));
        }
        let mut owner_inherits = false;
        let mut system_inherits = false;
        let mut owner_has_full_access = false;
        for index in 0..u32::from((*dacl).AceCount) {
            let mut ace = null_mut();
            if GetAce(dacl, index, &mut ace) == 0 {
                return Err(io::Error::last_os_error());
            }
            let header = &*ace.cast::<ACE_HEADER>();
            if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE {
                return Err(unsafe_path("Recovery DACL has an unexpected access rule"));
            }
            let sid_offset = offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            let ace_size = usize::from(header.AceSize);
            if ace_size < sid_offset + 8 {
                return Err(unsafe_path("Recovery DACL has a truncated SID"));
            }
            let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
            let sid = addr_of!((*ace).SidStart).cast_mut().cast::<u8>();
            if ace_size < sid_offset + 8 + 4 * usize::from(*sid.add(1)) {
                return Err(unsafe_path("Recovery DACL has a truncated SID"));
            }
            let sid = sid.cast();
            let grants_owner = EqualSid(sid, expected_owner) != 0;
            let grants_system = EqualSid(sid, system.0) != 0;
            if !grants_owner
                && !grants_system
                && administrators
                    .as_ref()
                    .is_none_or(|admins| EqualSid(sid, admins.0) == 0)
            {
                return Err(unsafe_path(
                    "Recovery DACL grants access to another principal",
                ));
            }
            let mask = (*ace).Mask;
            let flags = u32::from(header.AceFlags);
            let inherits =
                flags == OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE && mask == FILE_ALL_ACCESS;
            owner_inherits |= grants_owner && inherits;
            system_inherits |= grants_system && inherits;
            owner_has_full_access |= grants_owner
                && flags & windows_sys::Win32::Security::INHERIT_ONLY_ACE == 0
                && (mask & GENERIC_ALL != 0 || mask & FILE_ALL_ACCESS == FILE_ALL_ACCESS);
        }
        if policy == AccessPolicy::Directory && !(owner_inherits && system_inherits) {
            return Err(unsafe_path(
                "Journal directory DACL lacks private child inheritance",
            ));
        }
        if policy == AccessPolicy::Task && !owner_has_full_access {
            return Err(unsafe_path(
                "Recovery task DACL lacks full access for its owner",
            ));
        }
    }
    Ok(())
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn path_wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn unsafe_path(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

#[cfg(test)]
mod tests {
    use super::verify_task_access;

    const OWNER: &str = "S-1-5-21-1-2-3-1001";

    #[test]
    fn task_dacl_requires_the_owner_and_limits_access_to_trusted_sids() {
        let observed_shape = format!(
            "O:{OWNER}D:(A;ID;0x1f019f;;;BA)(A;ID;0x1f019f;;;SY)(A;ID;FA;;;{OWNER})(A;;FR;;;{OWNER})"
        );
        assert!(verify_task_access(&observed_shape, OWNER).is_ok());
        for unsafe_descriptor in [
            format!("O:{OWNER}D:(A;;GA;;;{OWNER})(A;;GR;;;WD)"),
            format!("O:{OWNER}D:(A;;GA;;;{OWNER})(D;;GR;;;BA)"),
            format!("O:{OWNER}D:(A;;FR;;;{OWNER})"),
            format!("O:{OWNER}D:(A;OIIO;GA;;;{OWNER})"),
            format!("O:{OWNER}"),
            format!("D:(A;;GA;;;{OWNER})"),
        ] {
            assert!(verify_task_access(&unsafe_descriptor, OWNER).is_err());
        }
    }
}
