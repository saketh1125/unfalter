use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use rustix::fd::AsFd;
use rustix::fs::{Dir, FileType, Mode, OFlags, fcntl_getfl, fcntl_setfl, fstat, open, openat};

use super::{
    StartupCoverage, StartupCoverageStatus, StartupEntry, StartupEvidence, StartupSnapshot,
    StartupSource, StartupState,
};
use crate::dashboard::{read_probe, start_probe};

const REFRESH_DEADLINE: Duration = Duration::from_secs(3);
const SYSTEMD_DEADLINE: Duration = Duration::from_secs(2);
const CONFIG_DIR_LIMIT: usize = 32;
const DIRECTORY_LIMIT: usize = 1024;
const ENTRY_LIMIT: usize = 256;
const DESKTOP_FILE_LIMIT: u64 = 64 * 1024;
const SYSTEMD_OUTPUT_LIMIT: usize = 256 * 1024;
const UNFINISHED: &str = "The source did not finish within the refresh deadline.";
const SCAN_LIMIT: &str = "The scan reached its read limit.";
const INCOMPLETE_XDG: &str = "Some autostart directories or entries could not be read.";
const UNTESTED_XDG: &str = "Some entries have desktop session or executable prerequisites.";
const SYSTEMD_SCOPE: &str = "Shows enabled user service, timer, socket and path unit files. Launch and runtime were not checked.";

static XDG_ACTIVE: AtomicBool = AtomicBool::new(false);
static SYSTEMD_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(super) fn read() -> StartupSnapshot {
    let deadline = Instant::now() + REFRESH_DEADLINE;
    let xdg = start_probe(&XDG_ACTIVE, read_xdg);
    let systemd = start_probe(&SYSTEMD_ACTIVE, read_systemd);
    let mut snapshot = read_probe(xdg, deadline).unwrap_or_else(|| StartupSnapshot {
        entries: Vec::new(),
        attribution: StartupCoverageStatus::Unsupported,
        coverage: [
            StartupSource::XdgUserAutostart,
            StartupSource::XdgSystemAutostart,
        ]
        .map(|source| coverage(source, StartupCoverageStatus::Unavailable, Some(UNFINISHED)))
        .into(),
    });
    let (entries, status) = read_probe(systemd, deadline).unwrap_or_else(|| {
        (
            Vec::new(),
            coverage(
                StartupSource::SystemdUserUnits,
                StartupCoverageStatus::Unavailable,
                Some(UNFINISHED),
            ),
        )
    });
    snapshot.entries.extend(entries);
    snapshot.coverage.push(status);
    snapshot
        .entries
        .sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    snapshot
}

fn coverage(
    source: StartupSource,
    status: StartupCoverageStatus,
    detail: Option<&'static str>,
) -> StartupCoverage {
    StartupCoverage {
        source,
        status,
        detail,
    }
}

fn entry(source: StartupSource, key: impl Hash, name: &str, state: StartupState) -> StartupEntry {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    let name: String = name
        .chars()
        .filter(|ch| !ch.is_control())
        .take(256)
        .collect();
    StartupEntry {
        id: format!("{source:?}:{:016x}", hasher.finish()),
        name,
        source,
        state,
        evidence: StartupEvidence::ConfigurationOnly,
    }
}

fn read_xdg() -> StartupSnapshot {
    let user = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(".config"))
        });
    let system = env::var_os("XDG_CONFIG_DIRS")
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| OsString::from("/etc/xdg"));
    let session = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    scan_xdg(
        user.as_deref(),
        env::split_paths(&system).filter(|path| path.is_absolute()),
        &session,
    )
}

fn scan_xdg(
    user: Option<&Path>,
    system: impl IntoIterator<Item = PathBuf>,
    session: &str,
) -> StartupSnapshot {
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    let mut higher_unread = false;
    let user = scan_autostart(
        StartupSource::XdgUserAutostart,
        user.map(Path::to_path_buf),
        session,
        &mut seen,
        &mut entries,
        &mut higher_unread,
    );
    let system = scan_autostart(
        StartupSource::XdgSystemAutostart,
        system,
        session,
        &mut seen,
        &mut entries,
        &mut higher_unread,
    );
    StartupSnapshot {
        attribution: StartupCoverageStatus::Unsupported,
        entries,
        coverage: vec![user, system],
    }
}

fn scan_autostart(
    source: StartupSource,
    dirs: impl IntoIterator<Item = PathBuf>,
    session: &str,
    seen: &mut HashSet<OsString>,
    entries: &mut Vec<StartupEntry>,
    higher_unread: &mut bool,
) -> StartupCoverage {
    let mut inspected = false;
    let mut incomplete = false;
    let mut limited = false;
    let mut conditional = false;
    let mut scanned = 0;
    let mut added = 0;
    for (index, dir) in dirs.into_iter().enumerate() {
        if index == CONFIG_DIR_LIMIT {
            limited = true;
            *higher_unread = true;
            break;
        }
        let directory = open(
            dir.join("autostart"),
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY,
            Mode::empty(),
        );
        let (directory, items) = match directory.and_then(|fd| {
            let items = Dir::read_from(&fd)?;
            Ok((fd, items))
        }) {
            Ok(directory) => directory,
            Err(rustix::io::Errno::NOENT) => {
                inspected = true;
                continue;
            }
            Err(_) => {
                incomplete = true;
                *higher_unread = true;
                continue;
            }
        };
        inspected = true;
        let mut missing_basenames = false;
        for item in items {
            if scanned == DIRECTORY_LIMIT || added == ENTRY_LIMIT {
                limited = true;
                *higher_unread = true;
                break;
            }
            scanned += 1;
            let Ok(item) = item else {
                incomplete = true;
                missing_basenames = true;
                continue;
            };
            let filename = OsStr::from_bytes(item.file_name().to_bytes());
            if Path::new(filename).extension() != Some(OsStr::new("desktop"))
                || !seen.insert(filename.to_owned())
            {
                continue;
            }
            let Ok(contents) = read_desktop_file(&directory, filename) else {
                incomplete = true;
                continue;
            };
            let fallback = Path::new(filename)
                .file_stem()
                .unwrap_or(filename)
                .to_string_lossy();
            match desktop_entry(&contents, &fallback, session) {
                Ok(Some((name, state))) => {
                    incomplete |= *higher_unread;
                    conditional |= state == StartupState::Unknown;
                    let state = if *higher_unread {
                        StartupState::Unknown
                    } else {
                        state
                    };
                    entries.push(entry(source, filename, &name, state));
                    added += 1;
                }
                Ok(None) => {}
                Err(()) => incomplete = true,
            }
        }
        *higher_unread |= missing_basenames;
        if limited {
            break;
        }
    }
    if !inspected {
        *higher_unread = true;
        coverage(
            source,
            StartupCoverageStatus::Unavailable,
            Some(INCOMPLETE_XDG),
        )
    } else if limited || incomplete {
        let detail = if limited { SCAN_LIMIT } else { INCOMPLETE_XDG };
        coverage(source, StartupCoverageStatus::Partial, Some(detail))
    } else {
        coverage(
            source,
            StartupCoverageStatus::Available,
            conditional.then_some(UNTESTED_XDG),
        )
    }
}

fn read_desktop_file(directory: impl AsFd, filename: &OsStr) -> io::Result<String> {
    // O_PATH pins the inode without opening a FIFO or invoking a device's open handler.
    let pinned = openat(
        directory,
        filename,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let stat = fstat(&pinned)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_size as u64 > DESKTOP_FILE_LIMIT
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let path = format!("/proc/self/fd/{}", pinned.as_raw_fd());
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let mut contents = String::new();
    let read = File::from(fd)
        .take(DESKTOP_FILE_LIMIT + 1)
        .read_to_string(&mut contents)?;
    if read as u64 > DESKTOP_FILE_LIMIT || contents.contains('\0') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(contents)
}

fn desktop_entry(
    contents: &str,
    fallback: &str,
    session: &str,
) -> Result<Option<(String, StartupState)>, ()> {
    let mut keys = HashMap::new();
    let mut in_entry = false;
    let mut found = false;
    for line in contents.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            if in_entry && std::mem::replace(&mut found, true) {
                return Err(());
            }
        } else if in_entry {
            let (key, value) = line.split_once('=').ok_or(())?;
            let key = key.trim();
            // Only the presence of Exec matters to this inventory.
            let value = if key == "Exec" && !value.trim().is_empty() {
                "present"
            } else {
                value.trim()
            };
            if key.is_empty() || keys.insert(key, value).is_some() {
                return Err(());
            }
        } else if !found {
            return Err(());
        }
    }
    if !found {
        return Err(());
    }
    let boolean = |key| match keys.get(key).copied() {
        None => Ok(None),
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        _ => Err(()),
    };
    let name = keys.get("Name").copied().filter(|name| !name.is_empty());
    if boolean("Hidden")? == Some(true) {
        return Ok(Some((
            name.map(display_name)
                .unwrap_or_else(|| fallback.to_owned()),
            StartupState::Disabled,
        )));
    }
    match keys.get("Type").copied() {
        Some("Application") => {}
        Some(_) => return Ok(None),
        None => return Err(()),
    }
    let name = display_name(name.ok_or(())?);
    let dbus = boolean("DBusActivatable")? == Some(true);
    if keys.get("Exec").copied().unwrap_or_default().is_empty() && !dbus {
        return Err(());
    }
    let only = keys.get("OnlyShowIn").copied();
    let not = keys.get("NotShowIn").copied();
    if only.is_some() && not.is_some() {
        return Err(());
    }
    let matches = |list: &str| {
        session
            .split(':')
            .filter(|desktop| !desktop.is_empty())
            .any(|desktop| list.split(';').any(|candidate| candidate == desktop))
    };
    let no_session = session.split(':').all(str::is_empty);
    let gnome = matches("GNOME");
    let gnome_enabled = boolean("X-GNOME-Autostart-enabled")?;
    let state = if (!no_session
        && (only.is_some_and(|list| !matches(list)) || not.is_some_and(matches)))
        || (gnome && gnome_enabled == Some(false))
    {
        StartupState::Disabled
    } else if (no_session && (only.is_some() || not.is_some() || gnome_enabled == Some(false)))
        || ["TryExec", "AutostartCondition", "X-KDE-autostart-condition"]
            .iter()
            .any(|key| keys.get(key).is_some_and(|value| !value.is_empty()))
    {
        StartupState::Unknown
    } else {
        StartupState::Configured
    };
    Ok(Some((name, state)))
}

fn display_name(value: &str) -> String {
    let mut name = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            name.push(ch);
            continue;
        }
        match chars.next() {
            Some('s' | 'n' | 'r' | 't') => name.push(' '),
            Some('\\') => name.push('\\'),
            Some(other) => {
                name.push('\\');
                name.push(other);
            }
            None => name.push('\\'),
        }
    }
    name
}

fn read_systemd() -> (Vec<StartupEntry>, StartupCoverage) {
    let source = StartupSource::SystemdUserUnits;
    let mut child = match Command::new("/usr/bin/systemctl")
        .args([
            "--user",
            "list-unit-files",
            "--type=service,timer,socket,path",
            "--state=enabled,enabled-runtime",
            "--no-legend",
            "--no-pager",
            "--plain",
            "--full",
        ])
        .env("LC_ALL", "C")
        .env("SYSTEMD_COLORS", "0")
        .env("SYSTEMD_URLIFY", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            let (status, detail) = if error.kind() == io::ErrorKind::NotFound {
                (
                    StartupCoverageStatus::Unsupported,
                    "systemctl is not installed at /usr/bin/systemctl.",
                )
            } else {
                (
                    StartupCoverageStatus::Unavailable,
                    "systemctl could not be started.",
                )
            };
            return (Vec::new(), coverage(source, status, Some(detail)));
        }
    };
    let output = systemd_output(&mut child, Instant::now() + SYSTEMD_DEADLINE);
    let _ = child.kill();
    let _ = child.wait();
    match output {
        Ok(output) => {
            let (entries, complete) = parse_systemd(&output);
            let (status, detail) = if complete {
                (StartupCoverageStatus::Available, SYSTEMD_SCOPE)
            } else {
                (
                    StartupCoverageStatus::Partial,
                    "Some enabled systemd user unit files could not be included.",
                )
            };
            (entries, coverage(source, status, Some(detail)))
        }
        Err(detail) => (
            Vec::new(),
            coverage(source, StartupCoverageStatus::Unavailable, Some(detail)),
        ),
    }
}

fn systemd_output(child: &mut Child, deadline: Instant) -> Result<Vec<u8>, &'static str> {
    const FAILED: &str = "systemctl could not read the user unit-file configuration.";
    let mut stdout = child.stdout.take().ok_or(FAILED)?;
    let flags = fcntl_getfl(&stdout).map_err(|_| FAILED)?;
    fcntl_setfl(&stdout, flags | OFlags::NONBLOCK).map_err(|_| FAILED)?;
    let mut output = Vec::new();
    let mut buffer = [0; 4096];
    let mut eof = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(UNFINISHED);
        }
        if !eof {
            match stdout.read(&mut buffer) {
                Ok(0) => eof = true,
                Ok(length) => {
                    if output.len() + length > SYSTEMD_OUTPUT_LIMIT {
                        return Err(SCAN_LIMIT);
                    }
                    output.extend_from_slice(&buffer[..length]);
                    continue;
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return Err(FAILED),
            }
        }
        if eof && let Some(status) = child.try_wait().map_err(|_| FAILED)? {
            return status.success().then_some(output).ok_or(FAILED);
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

fn parse_systemd(output: &[u8]) -> (Vec<StartupEntry>, bool) {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut complete = true;
    for line in output.split(|byte| *byte == b'\n') {
        let Ok(line) = std::str::from_utf8(line) else {
            complete = false;
            continue;
        };
        let mut fields = line.split_whitespace();
        let Some(name) = fields.next() else { continue };
        let Some(state) = fields.next() else {
            complete = false;
            continue;
        };
        if name.len() > 255
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b":_.-@\\".contains(&byte))
        {
            complete = false;
            continue;
        }
        let Some((stem, extension)) = name.rsplit_once('.') else {
            complete = false;
            continue;
        };
        if stem.ends_with('@')
            || !matches!(extension, "service" | "timer" | "socket" | "path")
            || !matches!(state, "enabled" | "enabled-runtime")
            || !seen.insert(name)
        {
            continue;
        }
        if entries.len() == ENTRY_LIMIT {
            complete = false;
            break;
        }
        entries.push(entry(
            StartupSource::SystemdUserUnits,
            name,
            name,
            StartupState::Enabled,
        ));
    }
    (entries, complete)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use rustix::fs::{CWD, mkfifoat};

    use super::*;

    fn desktop(name: &str, rules: &str) -> String {
        format!(
            "[Desktop Entry]\nType=Application\nName={name}\nExec=/private/token --secret\n{rules}"
        )
    }

    #[test]
    fn xdg_priority_and_hidden_mask_apply_by_basename() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let user = fixture.path().join("user");
        let system = fixture.path().join("system");
        let later = fixture.path().join("later");
        for base in [&user, &system, &later] {
            fs::create_dir_all(base.join("autostart"))?;
        }
        fs::write(user.join("autostart/app.desktop"), desktop("User", ""))?;
        fs::write(
            user.join("autostart/suppressed.desktop"),
            "[Desktop Entry]\nHidden=true\n",
        )?;
        fs::write(
            user.join("autostart/broken.desktop"),
            "invalid desktop file",
        )?;
        fs::write(
            system.join("autostart/app.desktop"),
            desktop("Overridden", ""),
        )?;
        fs::write(
            system.join("autostart/suppressed.desktop"),
            desktop("Suppressed system entry", ""),
        )?;
        fs::write(
            system.join("autostart/broken.desktop"),
            desktop("Shadowed by unreadable declaration", ""),
        )?;
        fs::write(
            system.join("autostart/tool.desktop"),
            desktop("First system directory", ""),
        )?;
        fs::write(
            later.join("autostart/tool.desktop"),
            desktop("Later system directory", ""),
        )?;

        let snapshot = scan_xdg(Some(&user), [system, later], "GNOME");
        assert_eq!(snapshot.entries.len(), 3);
        assert_eq!(snapshot.coverage[0].status, StartupCoverageStatus::Partial);
        assert!(snapshot.entries.iter().any(|entry| entry.name == "User"
            && entry.source == StartupSource::XdgUserAutostart
            && entry.state == StartupState::Configured));
        assert!(
            snapshot
                .entries
                .iter()
                .any(|entry| entry.name == "suppressed" && entry.state == StartupState::Disabled)
        );
        assert!(
            snapshot
                .entries
                .iter()
                .any(|entry| entry.name == "First system directory"
                    && entry.source == StartupSource::XdgSystemAutostart)
        );
        assert!(!serde_json::to_string(&snapshot)?.contains("/private/token"));
        Ok(())
    }

    #[test]
    fn xdg_rejects_malformed_and_special_files_and_marks_missing_home() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let system = fixture.path().join("system");
        fs::create_dir_all(system.join("autostart"))?;
        fs::write(system.join("autostart/bad.desktop"), "malformed")?;
        symlink("/dev/null", system.join("autostart/device.desktop"))?;
        mkfifoat(CWD, system.join("autostart/fifo.desktop"), Mode::RUSR)?;
        fs::write(
            system.join("autostart/oversized.desktop"),
            vec![0u8; DESKTOP_FILE_LIMIT as usize + 1],
        )?;
        fs::write(system.join("autostart/good.desktop"), desktop("Good", ""))?;
        symlink("good.desktop", system.join("autostart/link.desktop"))?;

        let snapshot = scan_xdg(None, [system], "GNOME");
        assert_eq!(
            snapshot.coverage[0].status,
            StartupCoverageStatus::Unavailable
        );
        assert_eq!(snapshot.coverage[1].status, StartupCoverageStatus::Partial);
        assert_eq!(snapshot.entries.len(), 2);
        assert!(
            snapshot
                .entries
                .iter()
                .all(|entry| entry.name == "Good" && entry.state == StartupState::Unknown)
        );
        let missing = fixture.path().join("missing");
        let empty = scan_xdg(Some(&missing), [missing.join("system")], "GNOME");
        assert!(empty.entries.is_empty());
        assert!(
            empty
                .coverage
                .iter()
                .all(|source| source.status == StartupCoverageStatus::Available)
        );
        Ok(())
    }

    #[test]
    fn desktop_session_rules_and_prerequisites_constrain_configuration() {
        let state = |rules, session| {
            desktop_entry(&desktop("App", rules), "fallback", session)
                .unwrap()
                .unwrap()
                .1
        };
        assert_eq!(
            state("OnlyShowIn=GNOME;\n", "GNOME:Unity"),
            StartupState::Configured
        );
        assert_eq!(
            state("NotShowIn=GNOME;\n", "GNOME:Unity"),
            StartupState::Disabled
        );
        assert_eq!(state("OnlyShowIn=KDE;\n", ""), StartupState::Unknown);
        assert_eq!(
            state("X-GNOME-Autostart-enabled=false\n", "GNOME"),
            StartupState::Disabled
        );
        assert_eq!(state("TryExec=missing\n", "GNOME"), StartupState::Unknown);
    }

    #[test]
    fn systemd_lists_only_supported_enabled_unit_instances() {
        let (entries, complete) = parse_systemd(
            b"\
agent.service enabled disabled\n\
job@hourly.timer enabled-runtime disabled\n\
listener.socket enabled enabled\n\
file.path enabled enabled\n\
job@.timer enabled disabled\n\
other.target enabled enabled\n\
disabled.service disabled enabled\n\
agent.service enabled disabled\n",
        );
        assert!(complete);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            [
                "agent.service",
                "job@hourly.timer",
                "listener.socket",
                "file.path"
            ],
        );
        assert!(
            entries
                .iter()
                .all(|entry| entry.state == StartupState::Enabled)
        );
    }

    #[test]
    fn native_read_returns_configuration_evidence_and_explicit_coverage() {
        let snapshot = read();
        assert_eq!(snapshot.attribution, StartupCoverageStatus::Unsupported);
        assert_eq!(
            snapshot
                .coverage
                .iter()
                .map(|coverage| coverage.source)
                .collect::<Vec<_>>(),
            [
                StartupSource::XdgUserAutostart,
                StartupSource::XdgSystemAutostart,
                StartupSource::SystemdUserUnits
            ]
        );
        assert!(
            snapshot
                .entries
                .iter()
                .all(|entry| entry.evidence == StartupEvidence::ConfigurationOnly)
        );
        assert!(snapshot.coverage.iter().all(|source| {
            source.status == StartupCoverageStatus::Available || source.detail.is_some()
        }));
    }
}
