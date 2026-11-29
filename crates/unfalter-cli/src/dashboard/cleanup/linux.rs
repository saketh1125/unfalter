use std::ffi::{CStr, OsStr};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fd::OwnedFd;
use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, ResolveFlags, Stat, fstat, mkdirat, open,
    openat, openat2, renameat_with, statat, unlinkat,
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
pub(super) const RECOVERY_PREFIX: &str = ".unfalter-cleanup-";
pub(super) type DirectoryIdentity = (u64, u64);

pub(super) enum Removal {
    Removed,
    Skipped,
    Retained(String),
}

struct Scope<'a> {
    home: &'a Path,
    relative: &'a Path,
    identity: DirectoryIdentity,
}

impl Scope<'_> {
    fn still_contains(&self, original: &Directory, staged: Option<&Staging>) -> bool {
        let check = || -> io::Result<bool> {
            let profile = Directory::anchor(self.home)?;
            let parent = profile.open_folder(self.relative)?;
            if parent.identity()? != self.identity || original.identity()? != self.identity {
                return Ok(false);
            }
            if let Some(staged) = staged {
                if profile.identity()? != staged.profile.identity()? {
                    return Ok(false);
                }
                let named_stage = profile.open_folder(Path::new(&staged.name))?;
                return Ok(named_stage.identity()? == staged.directory.identity()?);
            }
            Ok(true)
        };
        check().unwrap_or(false)
    }
}

struct Staging {
    name: String,
    profile: Directory,
    directory: Directory,
    initial_path: PathBuf,
}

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

    pub(super) fn identity(&self) -> io::Result<DirectoryIdentity> {
        let info = fstat(&self.fd)?;
        Ok((info.st_dev, info.st_ino))
    }

    fn path(&self) -> io::Result<PathBuf> {
        std::fs::read_link(format!("/proc/self/fd/{}", self.fd.as_raw_fd()))
    }

    pub(super) fn recovery_path(&self, name: &OsStr) -> io::Result<Option<String>> {
        let directory = self.open_folder(Path::new(name))?;
        let mut has_entries = false;
        directory.visit_names(|_| {
            has_entries = true;
            false
        })?;
        has_entries
            .then(|| {
                directory
                    .path()
                    .map(|path| path.to_string_lossy().into_owned())
            })
            .transpose()
    }

    pub(super) fn remove(
        &self,
        home: &Path,
        relative: &Path,
        parent_identity: DirectoryIdentity,
        name: &OsStr,
        expected: &Stamp,
    ) -> io::Result<Removal> {
        let scope = Scope {
            home,
            relative,
            identity: parent_identity,
        };
        if self.file_stamp(name)?.as_ref() != Some(expected) || !scope.still_contains(self, None) {
            return Ok(Removal::Skipped);
        }
        let staged = Self::create_staging(home)?;
        let result = if scope.still_contains(self, Some(&staged)) {
            renameat_with(
                &self.fd,
                name,
                &staged.directory.fd,
                name,
                RenameFlags::NOREPLACE,
            )
            .map(|_| self.finish_staged(&scope, &staged, name, expected))
            .map_err(io::Error::from)
        } else {
            Ok(Removal::Skipped)
        };
        // A file that could not be restored stays in the private staging folder.
        if let (Ok(current), Ok(expected)) = (
            staged.profile.open_folder(Path::new(&staged.name)),
            staged.directory.identity(),
        ) && current
            .identity()
            .is_ok_and(|identity| identity == expected)
        {
            let _ = unlinkat(&staged.profile.fd, &staged.name, AtFlags::REMOVEDIR);
        }
        result
    }

    fn create_staging(home: &Path) -> io::Result<Staging> {
        // A cache app can rotate its entire directory, so keep quarantine at the profile root.
        let profile = Self::anchor(home)?;
        let initial_parent = profile.path()?;
        let sequence = STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let name = format!(
            "{RECOVERY_PREFIX}{}-{:x}-{sequence:x}",
            std::process::id(),
            now.as_nanos()
        );
        mkdirat(&profile.fd, &name, Mode::RUSR | Mode::WUSR | Mode::XUSR)?;
        let directory = profile.open_folder(Path::new(&name))?;
        Ok(Staging {
            initial_path: initial_parent.join(&name),
            name,
            profile,
            directory,
        })
    }

    fn finish_staged(
        &self,
        scope: &Scope<'_>,
        staged: &Staging,
        name: &OsStr,
        expected: &Stamp,
    ) -> Removal {
        // Rename updates ctime. Recheck every other previewed property and reject hard links.
        let same = scope.still_contains(self, Some(staged))
            && staged.directory.file_stamp(name).is_ok_and(|current| {
                current.is_some_and(|current| {
                    current.device == expected.device
                        && current.identity == expected.identity
                        && current.modified == expected.modified
                        && current.bytes == expected.bytes
                        && current.links == 1
                })
            });
        if same && unlinkat(&staged.directory.fd, name, AtFlags::empty()).is_ok() {
            return Removal::Removed;
        }
        if renameat_with(
            &staged.directory.fd,
            name,
            &self.fd,
            name,
            RenameFlags::NOREPLACE,
        )
        .is_ok()
        {
            return Removal::Skipped;
        }
        if matches!(
            statat(&staged.directory.fd, name, AtFlags::SYMLINK_NOFOLLOW),
            Err(rustix::io::Errno::NOENT)
        ) {
            return Removal::Skipped;
        }
        let path = staged
            .directory
            .path()
            .unwrap_or_else(|_| staged.initial_path.clone());
        Removal::Retained(path.to_string_lossy().into_owned())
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

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::dashboard::cleanup::{category, scan_from};

    fn fixture(home: &Path) -> io::Result<(PathBuf, Directory, Stamp)> {
        let cache = home.join("cache");
        fs::create_dir(&cache)?;
        fs::write(cache.join("cache.bin"), b"approved")?;
        let directory = Directory::anchor(home)?.open_folder(Path::new("cache"))?;
        let stamp = directory
            .file_stamp(OsStr::new("cache.bin"))?
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok((cache, directory, stamp))
    }

    #[test]
    fn conflicting_restore_retains_the_replacement_under_its_original_name() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let (cache, directory, stamp) = fixture(home.path())?;
        let scope = Scope {
            home: home.path(),
            relative: Path::new("cache"),
            identity: directory.identity()?,
        };
        let staged = Directory::create_staging(home.path())?;
        fs::rename(cache.join("cache.bin"), home.path().join("approved-copy"))?;
        fs::write(cache.join("cache.bin"), b"replacement")?;
        fs::rename(
            cache.join("cache.bin"),
            staged.initial_path.join("cache.bin"),
        )?;
        fs::write(cache.join("cache.bin"), b"collision")?;

        let result = directory.finish_staged(&scope, &staged, OsStr::new("cache.bin"), &stamp);
        let Removal::Retained(recovery) = result else {
            panic!("expected retained recovery file")
        };
        assert_eq!(Path::new(&recovery), staged.initial_path);
        assert_eq!(fs::read(cache.join("cache.bin"))?, b"collision");
        assert_eq!(
            fs::read(Path::new(&recovery).join("cache.bin"))?,
            b"replacement"
        );
        let preview = scan_from(
            home.path().to_owned(),
            vec![category("cache", "Fixture", "", vec!["cache".into()])],
        )?;
        assert_eq!(preview.display().recovery_paths, vec![recovery]);
        Ok(())
    }

    #[test]
    fn moved_parent_refuses_staging_and_reports_a_conflicting_recovery_at_its_live_path()
    -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let (cache, directory, stamp) = fixture(home.path())?;
        let scope = Scope {
            home: home.path(),
            relative: Path::new("cache"),
            identity: directory.identity()?,
        };
        let name = OsStr::new("cache.bin");
        let staged = Directory::create_staging(home.path())?;
        fs::rename(cache.join(name), staged.initial_path.join(name))?;
        let moved = home.path().join("moved");
        fs::rename(&cache, &moved)?;
        fs::create_dir(&cache)?;
        fs::write(cache.join(name), b"new scoped entry")?;
        fs::write(moved.join(name), b"collision")?;

        let result = directory.finish_staged(&scope, &staged, name, &stamp);
        let Removal::Retained(recovery) = result else {
            panic!("expected retained moved file")
        };
        let recovered = home.path().join(&staged.name);
        assert_eq!(Path::new(&recovery), recovered);
        assert_eq!(fs::read(recovered.join(name))?, b"approved");
        assert_eq!(fs::read(cache.join(name))?, b"new scoped entry");
        let preview = scan_from(
            home.path().to_owned(),
            vec![category("cache", "Fixture", "", vec!["cache".into()])],
        )?;
        assert_eq!(preview.display().recovery_paths, vec![recovery]);
        let live = directory
            .file_stamp(name)?
            .ok_or(io::ErrorKind::InvalidData)?;
        assert!(matches!(
            directory.remove(home.path(), scope.relative, scope.identity, name, &live)?,
            Removal::Skipped
        ));
        assert_eq!(fs::read(moved.join(name))?, b"collision");
        assert_eq!(fs::read_dir(&moved)?.count(), 1);
        Ok(())
    }

    #[test]
    fn a_missing_staged_file_is_skipped_without_a_recovery_path() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let (cache, directory, stamp) = fixture(home.path())?;
        let scope = Scope {
            home: home.path(),
            relative: Path::new("cache"),
            identity: directory.identity()?,
        };
        let name = OsStr::new("cache.bin");
        let staged = Directory::create_staging(home.path())?;
        assert!(matches!(
            directory.finish_staged(&scope, &staged, name, &stamp),
            Removal::Skipped
        ));
        assert_eq!(fs::read(cache.join(name))?, b"approved");
        let preview = scan_from(
            home.path().to_owned(),
            vec![category("cache", "Fixture", "", vec!["cache".into()])],
        )?;
        assert!(preview.display().recovery_paths.is_empty());
        Ok(())
    }
}
