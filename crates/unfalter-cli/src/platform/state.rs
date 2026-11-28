use std::io;
use std::path::{Path, PathBuf};

pub(crate) fn create_directory(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

pub(crate) fn directory() -> io::Result<PathBuf> {
    #[cfg(windows)]
    let directory = absolute_env("LOCALAPPDATA").map(|base| base.join("Unfalter"));

    #[cfg(target_os = "linux")]
    let directory = absolute_env("XDG_STATE_HOME")
        .or_else(|| absolute_env("HOME").map(|home| home.join(".local/state")))
        .map(|base| base.join("unfalter"));

    #[cfg(any(windows, target_os = "linux"))]
    return directory
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "state directory unavailable"));

    #[cfg(not(any(windows, target_os = "linux")))]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "state directory unsupported",
    ))
}

#[cfg(any(windows, target_os = "linux"))]
fn absolute_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// Check the current storage before creating directories or opening SQLite in WAL mode.
pub(crate) fn ensure_local(path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "state path must be absolute",
        ));
    }

    #[cfg(windows)]
    reject_remote_root(path)?;

    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(resolved) => return check_filesystem(&resolved),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A dangling alias must fail closed instead of inheriting its parent's status.
                match ancestor.symlink_metadata() {
                    Ok(_) => return Err(error),
                    Err(metadata_error) if metadata_error.kind() == io::ErrorKind::NotFound => {}
                    Err(metadata_error) => return Err(metadata_error),
                }
            }
            Err(error) => return Err(error),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "state path has no existing ancestor",
    ))
}

#[cfg(target_os = "linux")]
fn check_filesystem(path: &Path) -> io::Result<()> {
    // statfs cannot distinguish local FUSE mounts from remote ones such as SSHFS.
    // This detects known shared filesystems but cannot identify arbitrary backing storage.
    let filesystem = rustix::fs::statfs(path)?;
    match filesystem.f_type as u32 {
        0x6969      // NFS
        | 0x517b | 0xff53_4d42 | 0xfe53_4d42 // SMB, CIFS, SMB2
        | 0x5346_414f | 0x6b41_4653 // AFS
        | 0x00c3_6400 | 0x7375_7245 | 0x564c // Ceph, Coda, NCP
        | 0x7461_636f | 0x0116_1970 // OCFS2, GFS2
        | 0x0102_1997 | 0x6573_5546 => Err(unsupported_storage()), // 9P, FUSE
        _ => Ok(()),
    }
}

#[cfg(windows)]
fn reject_remote_root(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;

    const DRIVE_REMOTE: u32 = 4;

    if let Some(Component::Prefix(prefix)) = path.components().next()
        && matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    {
        return Err(unsupported_storage());
    }

    if let Some(root) = path.ancestors().last() {
        let root: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the input is a NUL-terminated UTF-16 root path.
        if unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOTE {
            return Err(unsupported_storage());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn check_filesystem(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_RAMDISK: u32 = 6;

    reject_remote_root(path)?;
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut volume = vec![0; path.len() + 1];
    // SAFETY: both UTF-16 buffers are valid, the input is NUL terminated, and
    // the output length is expressed in UTF-16 code units.
    if unsafe { GetVolumePathNameW(path.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: GetVolumePathNameW returned a NUL-terminated volume root.
    match unsafe { GetDriveTypeW(volume.as_ptr()) } {
        DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_RAMDISK => Ok(()),
        _ => Err(unsupported_storage()),
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn check_filesystem(_path: &Path) -> io::Result<()> {
    Err(unsupported_storage())
}

fn unsupported_storage() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "state storage is not supported for SQLite WAL",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_state_path_is_rejected() {
        let error = ensure_local(Path::new("relative/state")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(windows)]
    #[test]
    fn unc_state_paths_are_rejected_without_accessing_the_share() {
        for path in [r"\\server\share\Unfalter", r"\\?\UNC\server\share\Unfalter"] {
            let error = ensure_local(Path::new(path)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        }
    }
}
