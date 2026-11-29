use std::ffi::{CStr, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fd::OwnedFd;
use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, ResolveFlags, Stat, fstat, mkdirat, open,
    openat, openat2, renameat_with, unlinkat,
};

use super::{Stamp, valid_name};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW);
const RESOLVE: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_XDEV);
static STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(super) fn profile() -> io::Result<PathBuf> {
    // SAFETY: reading the real and effective IDs has no preconditions.
    let (uid, euid) = unsafe { (libc::getuid(), libc::geteuid()) };
    if euid == 0 || euid != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Open Unfalter as a standard user to clean user caches.",
        ));
    }
    let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut bytes = [0u8; 16 * 1024];
    let mut result = std::ptr::null_mut();
    // SAFETY: the output pointers and workspace buffer are valid for their declared sizes.
    let code = unsafe {
        libc::getpwuid_r(
            uid,
            record.as_mut_ptr(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            &mut result,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code));
    }
    if result.is_null() {
        return Err(io::ErrorKind::NotFound.into());
    }
    // SAFETY: successful getpwuid_r set result to an initialized passwd with a NUL-terminated home.
    let home = unsafe { CStr::from_ptr((*result).pw_dir) };
    let home = PathBuf::from(OsStr::from_bytes(home.to_bytes()));
    if !home.is_absolute() || home.components().count() < 2 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(home)
}

pub(super) struct Directory {
    fd: OwnedFd,
    owner: u32,
}

impl Directory {
    pub(super) fn anchor(path: &Path) -> io::Result<Self> {
        let mut parts = path.components();
        if parts.next() != Some(Component::RootDir) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut fd = open("/", DIRECTORY, Mode::empty())?;
        for part in parts {
            let Component::Normal(part) = part else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            fd = openat(&fd, part, DIRECTORY, Mode::empty())?;
        }
        // SAFETY: reading the effective user ID has no preconditions.
        let owner = unsafe { libc::geteuid() };
        if fstat(&fd)?.st_uid != owner {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self { fd, owner })
    }

    pub(super) fn open_folder(&self, path: &Path) -> io::Result<Self> {
        if !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let fd = openat2(&self.fd, path, DIRECTORY, Mode::empty(), RESOLVE)?;
        if fstat(&fd)?.st_uid != self.owner {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self {
            fd,
            owner: self.owner,
        })
    }

    pub(super) fn visit_names(&self, mut visit: impl FnMut(&OsStr) -> bool) -> io::Result<()> {
        for entry in Dir::read_from(&self.fd)? {
            let entry = entry?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if valid_name(name) && !visit(name) {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn file_stamp(&self, name: &OsStr) -> io::Result<Option<Stamp>> {
        if !valid_name(name) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let fd = openat2(
            &self.fd,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            RESOLVE,
        )?;
        Ok(file_stamp(fstat(&fd)?, self.owner))
    }

    pub(super) fn remove(&self, name: &OsStr, expected: &Stamp) -> io::Result<bool> {
        if self.file_stamp(name)?.as_ref() != Some(expected) {
            return Ok(false);
        }
        // Stage into a private directory first. The name may change after the check above,
        // so test the exact file again after it has been moved out of the cache directory.
        let sequence = STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let staging_name = format!(
            ".unfalter-cleanup-{}-{:x}-{sequence:x}",
            std::process::id(),
            now.as_nanos()
        );
        mkdirat(
            &self.fd,
            &staging_name,
            Mode::RUSR | Mode::WUSR | Mode::XUSR,
        )?;
        let result = self.remove_staged(name, expected, &staging_name);
        // A file that could not be restored stays in the private staging folder.
        let _ = unlinkat(&self.fd, &staging_name, AtFlags::REMOVEDIR);
        result
    }

    fn remove_staged(
        &self,
        name: &OsStr,
        expected: &Stamp,
        staging_name: &str,
    ) -> io::Result<bool> {
        let staging = self.open_folder(Path::new(staging_name))?;
        renameat_with(
            &self.fd,
            name,
            &staging.fd,
            "candidate",
            RenameFlags::NOREPLACE,
        )?;
        let same = staging
            .file_stamp(OsStr::new("candidate"))
            .is_ok_and(|current| {
                current.is_some_and(|current| {
                    current.device == expected.device
                        && current.identity == expected.identity
                        && current.modified == expected.modified
                        && current.bytes == expected.bytes
                        && current.links == 1
                })
            });
        if same && unlinkat(&staging.fd, "candidate", AtFlags::empty()).is_ok() {
            return Ok(true);
        }
        renameat_with(
            &staging.fd,
            "candidate",
            &self.fd,
            name,
            RenameFlags::NOREPLACE,
        )?;
        Ok(false)
    }
}

fn file_stamp(info: Stat, owner: u32) -> Option<Stamp> {
    if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile || info.st_uid != owner {
        return None;
    }
    let modified = UNIX_EPOCH.checked_add(Duration::new(
        u64::try_from(info.st_mtime).ok()?,
        u32::try_from(info.st_mtime_nsec).ok()?,
    ))?;
    Some(Stamp {
        device: info.st_dev,
        identity: info.st_ino,
        modified,
        changed: Some((info.st_ctime, info.st_ctime_nsec as i64)),
        bytes: u64::try_from(info.st_size).ok()?,
        links: info.st_nlink,
    })
}
