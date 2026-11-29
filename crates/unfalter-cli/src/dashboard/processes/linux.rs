use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{MAX_PROCESSES, ProcessEntry, changed, protected, review};

pub(super) const SOURCE: &str = "Linux resident memory (RSS)";

struct Stat {
    name: String,
    parent: u32,
    started: u64,
}

struct Details {
    stat: Stat,
    path: Option<PathBuf>,
    identity: String,
    memory_bytes: Option<u64>,
    owned: bool,
}

#[derive(Clone, Copy)]
struct User {
    uid: u32,
    gid: u32,
}

impl User {
    fn current() -> Option<Self> {
        // SAFETY: Reading the calling process's IDs takes no arguments.
        let (uid, euid, gid, egid) = unsafe {
            (
                libc::getuid(),
                libc::geteuid(),
                libc::getgid(),
                libc::getegid(),
            )
        };
        (uid != 0 && uid == euid && gid == egid).then_some(Self { uid, gid })
    }
}

impl Details {
    fn read(pid: u32, user: Option<User>) -> Option<Self> {
        let directory = Path::new("/proc").join(pid.to_string());
        let stat = read_text(&directory.join("stat")).and_then(|text| parse_stat(&text))?;
        let status = read_text(&directory.join("status"));
        let executable = directory.join("exe");
        let path = fs::read_link(&executable).ok();
        let identity = match (path.as_ref(), fs::metadata(&executable).ok()) {
            (Some(image), Some(metadata)) if metadata.is_file() => format!(
                "{:x}:{:x}:{:x}:{}",
                stat.started,
                metadata.dev(),
                metadata.ino(),
                image.to_string_lossy()
            ),
            _ => String::new(),
        };
        let memory_bytes = status
            .as_deref()
            .and_then(|status| field(status, "VmRSS:"))
            .and_then(read_rss);
        let owned = status
            .as_deref()
            .zip(user)
            .is_some_and(|(status, user)| ordinary_owner(status, user));
        Some(Self {
            stat,
            path,
            identity,
            memory_bytes,
            owned,
        })
    }

    fn known_app(&self) -> bool {
        self.path.as_deref().is_some_and(known_app)
    }

    fn can_stop(&self, pid: u32, ancestors: &[u32], approved: bool) -> bool {
        pid > 4 && !ancestors.contains(&pid) && self.owned && !self.identity.is_empty() && approved
    }
}

pub(super) fn list() -> io::Result<Vec<ProcessEntry>> {
    let ancestors = ancestor_ids();
    let user = User::current();
    Ok(fs::read_dir("/proc")?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .take(MAX_PROCESSES)
        .filter_map(|pid| {
            let details = Details::read(pid, user)?;
            let known = details.known_app();
            let can_stop = details.can_stop(pid, &ancestors, known);
            let review = review(
                details.owned && known,
                details.owned
                    && details.path.as_ref().is_some_and(|path| {
                        path.starts_with("/tmp") || path.starts_with("/var/tmp")
                    }),
            );
            Some(ProcessEntry {
                pid,
                parent_pid: (details.stat.parent != 0).then_some(details.stat.parent),
                identity: details.identity,
                name: details.stat.name,
                path: details.path.map(|path| path.to_string_lossy().into_owned()),
                memory_bytes: details.memory_bytes,
                review,
                can_stop,
            })
        })
        .collect())
}

pub(super) fn stop(pid: u32, identity: &str) -> io::Result<()> {
    stop_with_policy(pid, identity, known_app)
}

fn stop_with_policy(
    pid: u32,
    identity: &str,
    approved: impl FnOnce(&Path) -> bool,
) -> io::Result<()> {
    let user = User::current().ok_or_else(protected)?;
    let ancestors = ancestor_ids();
    if ancestors.contains(&pid) {
        return Err(protected());
    }
    let process = open_pidfd(pid)?;
    let details = Details::read(pid, Some(user)).ok_or_else(changed)?;
    if details.identity != identity {
        return Err(changed());
    }
    if !details.can_stop(
        pid,
        &ancestors,
        details.path.as_deref().is_some_and(approved),
    ) {
        return Err(protected());
    }
    request_stop(&process)
}

fn open_pidfd(pid: u32) -> io::Result<OwnedFd> {
    let native_pid = libc::pid_t::try_from(pid).map_err(|_| changed())?;
    // SAFETY: pidfd_open is called with the numeric PID and its documented zero flags.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, native_pid, 0u32) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: A successful pidfd_open returns one owned file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn request_stop(process: &OwnedFd) -> io::Result<()> {
    // SAFETY: The stable pidfd refers to the opened process, never to a later process
    // using the same numeric PID. Passing a null siginfo is documented.
    if unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            process.as_raw_fd(),
            libc::SIGTERM,
            std::ptr::null::<libc::siginfo_t>(),
            0u32,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn ancestor_ids() -> Vec<u32> {
    let mut current = std::process::id();
    let mut ancestors = Vec::new();
    while current != 0 && !ancestors.contains(&current) {
        ancestors.push(current);
        current = read_text(&Path::new("/proc").join(current.to_string()).join("stat"))
            .and_then(|text| parse_stat(&text))
            .map_or(0, |stat| stat.parent);
    }
    ancestors
}

fn known_app(path: &Path) -> bool {
    [
        "/opt/lm-studio/lm-studio",
        "/opt/discord/Discord",
        "/opt/Discord/Discord",
        "/usr/lib/discord/Discord",
        "/usr/lib/slack/slack",
        "/opt/spotify/spotify",
        "/usr/share/spotify/spotify",
    ]
    .iter()
    .any(|candidate| path == Path::new(candidate))
}

fn read_text(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(65_537).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= 65_536).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

fn parse_stat(text: &str) -> Option<Stat> {
    let (_, named) = text.split_once(" (")?;
    let (name, values) = named.rsplit_once(") ")?;
    let mut fields = values.split_whitespace();
    let parent = fields.nth(1)?.parse().ok()?;
    let started = fields.nth(17)?.parse().ok()?;
    Some(Stat {
        name: name.into(),
        parent,
        started,
    })
}

fn field<'a>(status: &'a str, name: &str) -> Option<&'a str> {
    status
        .lines()
        .find_map(|line| line.strip_prefix(name))
        .map(str::trim)
}

fn read_rss(value: &str) -> Option<u64> {
    let mut words = value.split_whitespace();
    let size = words.next()?.parse::<u64>().ok()?;
    if words.next()? != "kB" {
        return None;
    }
    size.checked_mul(1024)
}

fn ordinary_owner(status: &str, user: User) -> bool {
    [("Uid:", user.uid), ("Gid:", user.gid)]
        .iter()
        .all(|(name, expected)| {
            field(status, name).is_some_and(|ids| {
                let mut ids = ids.split_whitespace();
                (0..4).all(|_| ids.next().and_then(|id| id.parse::<u32>().ok()) == Some(*expected))
            })
        })
        && ["CapPrm:", "CapEff:", "CapAmb:"].iter().all(|name| {
            field(status, name).and_then(|caps| u64::from_str_radix(caps, 16).ok()) == Some(0)
        })
}

#[cfg(test)]
mod tests {
    use super::super::fixture::DisposableChild;
    use super::super::stop_process;
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn native_stop_ends_only_the_disposable_child() -> io::Result<()> {
        let mut child = DisposableChild::launch()?;
        let mut bystander = DisposableChild::launch()?;
        let user = User::current();
        let details = Details::read(child.pid(), user).ok_or_else(changed)?;
        let denial = stop_process(child.pid(), &details.identity)
            .expect_err("The test harness is not an allowlisted app");
        assert_eq!(denial.kind(), io::ErrorKind::PermissionDenied);
        let fixture = details.path.as_deref().ok_or_else(changed)?;
        let exact_fixture = |path: &Path| path == fixture;
        if user.is_some() {
            let stale = stop_with_policy(child.pid(), "stale", exact_fixture)
                .expect_err("A stale creation identity must not authorize a stop");
            assert_eq!(stale.kind(), io::ErrorKind::NotFound);
            assert!(child.is_running()?);
            stop_with_policy(child.pid(), &details.identity, exact_fixture)?;
        } else {
            let denied = stop_with_policy(child.pid(), &details.identity, exact_fixture)
                .expect_err("The stop path does not accept elevated callers");
            assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
            request_stop(&open_pidfd(child.pid())?)?;
        }
        assert_eq!(child.wait()?.signal(), Some(libc::SIGTERM));
        assert!(bystander.is_running()?);
        Ok(())
    }

    #[test]
    fn stat_reads_parent_and_start_after_a_name_with_spaces_and_parentheses() {
        let stat = parse_stat(
            "41 (app (portable) 2) S 12 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 987 0 0",
        )
        .unwrap();
        assert_eq!(stat.name, "app (portable) 2");
        assert_eq!(stat.parent, 12);
        assert_eq!(stat.started, 987);
    }

    #[test]
    fn privileged_processes_fail_owner_admission() {
        let unprivileged = "Uid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\nCapPrm:\t0000\nCapEff:\t0000\nCapAmb:\t0000\n";
        let user = User {
            uid: 1000,
            gid: 1000,
        };
        assert!(ordinary_owner(unprivileged, user));
        assert!(!ordinary_owner(unprivileged, User { gid: 1001, ..user }));
        assert!(!ordinary_owner(
            &unprivileged.replace("CapEff:\t0000", "CapEff:\t0001"),
            user
        ));
    }
}
