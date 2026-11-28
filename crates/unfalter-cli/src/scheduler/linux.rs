use std::env;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::{JobState, JobStatus, PowerSource, ScheduleError};

const SERVICE: &str = "unfalter-light.service";
const TIMER: &str = "unfalter-light.timer";
const TIMER_FILE: &str = "\
# Managed by Unfalter
[Unit]
Description=Unfalter light collection timer

[Timer]
OnActiveSec=5min
OnUnitActiveSec=5min
AccuracySec=1min
Persistent=no
WakeSystem=no
Unit=unfalter-light.service

[Install]
WantedBy=timers.target
";
const SERVICE_HEAD: &str = "\
# Managed by Unfalter
[Unit]
Description=Unfalter light collection

[Service]
Type=oneshot
TimeoutStartSec=15s
TimeoutStartFailureMode=kill
TimeoutStopSec=1s
ExecStart=:\"";
const SERVICE_TAIL: &str = "\" collect --tier light --scheduled --json\n";
const UNIT_PROPERTIES: &str =
    "--property=LoadState,FragmentPath,DropInPaths,UnitFileState,ActiveState";

pub(super) fn status() -> Result<JobStatus, ScheduleError> {
    let directory = unit_directory()?;
    let timer = unit_info(TIMER)?;
    let service = unit_info(SERVICE)?;
    let state = timer_state(timer.as_deref(), &directory)?;
    verify_unit(service.as_deref(), &directory.join(SERVICE), owned_service)?;

    if matches!(state, JobState::Enabled) && service.is_none() {
        return Err(ScheduleError::Conflict);
    }
    let last_result = service
        .and_then(|_| systemctl(&["show", "--property=ExecMainCode,ExecMainStatus", SERVICE]).ok())
        .as_deref()
        .and_then(last_exit_code);
    Ok(JobStatus { state, last_result })
}

pub(super) fn enable(executable: &Path, _start_boundary: &str) -> Result<(), ScheduleError> {
    if effective_uid()? == 0 {
        return Err(ScheduleError::Denied);
    }
    let service_file = service_file(executable)?;
    let directory = unit_directory()?;
    fs::create_dir_all(&directory).map_err(io_error)?;
    let _lease = lock_directory(File::open(&directory).map_err(io_error)?)?;
    systemctl(&["daemon-reload"])?;

    let timer = unit_info(TIMER)?;
    let service = unit_info(SERVICE)?;
    let previous = timer_state(timer.as_deref(), &directory)?;
    let timer_path = directory.join(TIMER);
    let service_path = directory.join(SERVICE);
    verify_unit(service.as_deref(), &service_path, |found| {
        found == service_file
    })?;
    verify_destination(&timer_path, TIMER_FILE)?;
    verify_destination(&service_path, &service_file)?;

    let mut created_service = false;
    let mut created_timer = false;
    let mut attempted_registration = false;
    let result = (|| {
        created_service = install_unit(&directory, &service_path, &service_file)?;
        created_timer = install_unit(&directory, &timer_path, TIMER_FILE)?;
        if created_service || created_timer {
            systemctl(&["daemon-reload"])?;
        }
        let timer = unit_info(TIMER)?;
        let service = unit_info(SERVICE)?;
        if timer.is_none() || service.is_none() {
            return Err(ScheduleError::OperationFailed);
        }
        timer_state(timer.as_deref(), &directory)?;
        verify_unit(service.as_deref(), &service_path, |found| {
            found == service_file
        })?;

        attempted_registration = true;
        systemctl(&["enable", "--now", TIMER])?;
        let registered = unit_info(TIMER)?;
        if registered.as_deref().is_some_and(|info| {
            property(info, "UnitFileState") == Some("enabled")
                && property(info, "ActiveState") == Some("active")
        }) && matches!(status()?.state, JobState::Enabled)
        {
            return Ok(());
        }
        Err(ScheduleError::OperationFailed)
    })();
    if result.is_err() {
        if attempted_registration && !matches!(previous, JobState::Enabled) {
            let _ = systemctl(&["disable", "--now", TIMER]);
        }
        if created_timer {
            remove_if_unchanged(&timer_path, TIMER_FILE);
        }
        if created_service {
            remove_if_unchanged(&service_path, &service_file);
        }
        if created_timer || created_service {
            let _ = systemctl(&["daemon-reload"]);
        }
    }
    result
}

pub(super) fn disable() -> Result<(), ScheduleError> {
    if effective_uid()? == 0 {
        return Err(ScheduleError::Denied);
    }
    let directory = unit_directory()?;
    let _lease = match File::open(&directory) {
        Ok(file) => Some(lock_directory(file)?),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(io_error(error)),
    };
    let timer = unit_info(TIMER)?;
    let service = unit_info(SERVICE)?;
    let service_path = directory.join(SERVICE);
    let timer_path = directory.join(TIMER);
    let state = timer_state(timer.as_deref(), &directory)?;
    verify_unit(service.as_deref(), &service_path, owned_service)?;
    verify_destination(&timer_path, TIMER_FILE)?;
    let service_file = read_unit(&service_path)?;
    if service_file
        .as_deref()
        .is_some_and(|contents| !owned_service(contents))
    {
        return Err(ScheduleError::Conflict);
    }
    if matches!(state, JobState::Enabled) {
        systemctl(&["disable", "--now", TIMER])?;
        if matches!(
            timer_state(unit_info(TIMER)?.as_deref(), &directory)?,
            JobState::Enabled
        ) {
            return Err(ScheduleError::OperationFailed);
        }
    }
    let removed_timer = remove_unit(&timer_path, TIMER_FILE)?;
    let removed_service = service_file
        .as_deref()
        .map(|contents| remove_unit(&service_path, contents))
        .transpose()?
        .unwrap_or(false);
    if removed_timer || removed_service {
        systemctl(&["daemon-reload"])?;
    }
    Ok(())
}

fn unit_directory() -> Result<PathBuf, ScheduleError> {
    let base = absolute_env_path("XDG_CONFIG_HOME")
        .or_else(|| absolute_env_path("HOME").map(|home| home.join(".config")))
        .ok_or(ScheduleError::Unsupported)?;
    Ok(base.join("systemd/user"))
}

fn absolute_env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn lock_directory(directory: File) -> Result<File, ScheduleError> {
    rustix::fs::flock(
        &directory,
        rustix::fs::FlockOperation::NonBlockingLockExclusive,
    )
    .map_err(|error| io_error(io::Error::from_raw_os_error(error.raw_os_error())))?;
    Ok(directory)
}

fn service_file(executable: &Path) -> Result<String, ScheduleError> {
    let path = executable
        .to_str()
        .filter(|value| {
            executable.is_absolute()
                && !value.chars().any(|character| {
                    character.is_ascii_control() || matches!(character, '\\' | '"' | '\'')
                })
        })
        .ok_or(ScheduleError::Unsupported)?;
    Ok(format!(
        "{SERVICE_HEAD}{}{SERVICE_TAIL}",
        path.replace('%', "%%")
    ))
}

fn owned_service(contents: &str) -> bool {
    contents
        .strip_prefix(SERVICE_HEAD)
        .and_then(|rest| rest.strip_suffix(SERVICE_TAIL))
        .is_some_and(|path| {
            path.starts_with('/')
                && !path.chars().any(|character| {
                    character.is_ascii_control() || matches!(character, '\\' | '"' | '\'')
                })
                && !path.replace("%%", "").contains('%')
        })
}

fn read_unit(path: &Path) -> Result<Option<String>, ScheduleError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= 16_384 => {}
        Ok(_) => return Err(ScheduleError::Conflict),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(error)),
    }
    let mut contents = String::new();
    File::open(path)
        .map_err(io_error)?
        .take(16_385)
        .read_to_string(&mut contents)
        .map_err(|error| {
            if error.kind() == ErrorKind::InvalidData {
                ScheduleError::Conflict
            } else {
                io_error(error)
            }
        })?;
    Ok(Some(contents))
}

fn verify_destination(path: &Path, expected: &str) -> Result<(), ScheduleError> {
    if read_unit(path)?.is_some_and(|found| found != expected) {
        return Err(ScheduleError::Conflict);
    }
    Ok(())
}

fn install_unit(directory: &Path, path: &Path, expected: &str) -> Result<bool, ScheduleError> {
    if let Some(contents) = read_unit(path)? {
        return if contents == expected {
            Ok(false)
        } else {
            Err(ScheduleError::Conflict)
        };
    }
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(io_error)?;
    file.write_all(expected.as_bytes()).map_err(io_error)?;
    file.persist_noclobber(path).map_err(|failure| {
        if failure.error.kind() == ErrorKind::AlreadyExists {
            ScheduleError::Conflict
        } else {
            io_error(failure.error)
        }
    })?;
    Ok(true)
}

fn remove_if_unchanged(path: &Path, expected: &str) {
    let _ = remove_unit(path, expected);
}

fn remove_unit(path: &Path, expected: &str) -> Result<bool, ScheduleError> {
    match read_unit(path)?.as_deref() {
        Some(contents) if contents == expected => {
            fs::remove_file(path).map_err(io_error)?;
            Ok(true)
        }
        Some(_) => Err(ScheduleError::Conflict),
        None => Ok(false),
    }
}

fn unit_info(unit: &str) -> Result<Option<String>, ScheduleError> {
    let output = systemctl_output(&["--all", "show", UNIT_PROPERTIES, unit])?;
    let contents = String::from_utf8_lossy(&output.stdout);
    match property(&contents, "LoadState") {
        Some("not-found") => Ok(None),
        Some("loaded") if output.status.success() => Ok(Some(contents.into_owned())),
        Some(_) => Err(ScheduleError::Conflict),
        None => Err(command_error(&output)),
    }
}

fn verify_unit(
    info: Option<&str>,
    path: &Path,
    owned: impl FnOnce(&str) -> bool,
) -> Result<(), ScheduleError> {
    let Some(info) = info else {
        return Ok(());
    };
    let Some(fragment) = property(info, "FragmentPath").filter(|value| !value.is_empty()) else {
        return Err(ScheduleError::Conflict);
    };
    let fragment = Path::new(fragment);
    if has_user_dropin(info)
        || !read_unit(path)?.is_some_and(|contents| owned(&contents))
        || fs::canonicalize(fragment).map_err(io_error)?
            != fs::canonicalize(path).map_err(io_error)?
    {
        return Err(ScheduleError::Conflict);
    }
    Ok(())
}

// Only treat user-writable drop-ins as a conflict indicator. System-provided
// drop-ins (under /usr/lib/, /run/systemd/, /etc/systemd/) are immutable and
// cannot be placed there by an ordinary user; treating them as conflicts causes
// spurious SCHEDULER_CONFLICT errors on distributions such as Fedora that ship
// global service.d drop-ins (e.g. 10-timeout-abort.conf).
fn has_user_dropin(info: &str) -> bool {
    property(info, "DropInPaths").is_some_and(|paths| {
        paths.split_ascii_whitespace().any(|p| {
            !p.starts_with("/usr/lib/")
                && !p.starts_with("/run/systemd/")
                && !p.starts_with("/etc/systemd/")
        })
    })
}

fn timer_state(info: Option<&str>, directory: &Path) -> Result<JobState, ScheduleError> {
    verify_unit(info, &directory.join(TIMER), |contents| {
        contents == TIMER_FILE
    })?;
    let Some(info) = info else {
        return Ok(JobState::Absent);
    };
    match (
        property(info, "UnitFileState"),
        property(info, "ActiveState"),
    ) {
        (Some("enabled" | "enabled-runtime"), _) | (_, Some("active" | "activating")) => {
            Ok(JobState::Enabled)
        }
        (Some("disabled"), Some("inactive" | "failed" | "deactivating")) => Ok(JobState::Disabled),
        _ => Err(ScheduleError::Conflict),
    }
}

fn last_exit_code(contents: &str) -> Option<i32> {
    let status = property(contents, "ExecMainStatus")?.parse::<i32>().ok()?;
    match property(contents, "ExecMainCode")? {
        "1" => Some(status),
        "2" | "3" => status.checked_neg(),
        _ => None,
    }
}

fn property<'a>(contents: &'a str, name: &str) -> Option<&'a str> {
    contents.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key == name).then_some(value)
    })
}

pub(super) fn power_for_session() -> Result<Option<PowerSource>, ScheduleError> {
    let uid = effective_uid()?.to_string();
    let output = native_command(
        "loginctl",
        &["--all", "show-user", "--property=Sessions", "--", &uid],
    )?;
    let sessions = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("not logged in or lingering") || stderr.contains("known or logged in") {
            return Ok(None);
        }
        return Err(command_error(&output));
    }
    let sessions = property(&sessions, "Sessions").ok_or(ScheduleError::OperationFailed)?;
    for id in sessions.split_ascii_whitespace() {
        let output = native_command(
            "loginctl",
            &["show-session", "--property=Class,State", "--", id],
        )?;
        if !output.status.success() {
            // An individual session can disappear between the two logind queries.
            continue;
        }
        let session = String::from_utf8_lossy(&output.stdout);
        if matches!(
            property(&session, "Class"),
            Some("user" | "user-early" | "user-light" | "user-early-light")
        ) && matches!(property(&session, "State"), Some("active" | "online"))
        {
            return Ok(Some(power_source()));
        }
    }
    Ok(None)
}

fn effective_uid() -> Result<u32, ScheduleError> {
    let status = fs::read_to_string("/proc/self/status").map_err(io_error)?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|uids| uids.split_ascii_whitespace().nth(1))
        .and_then(|uid| uid.parse().ok())
        .ok_or(ScheduleError::Unsupported)
}

fn power_source() -> PowerSource {
    let Ok(entries) = fs::read_dir("/sys/class/power_supply") else {
        return PowerSource::Unknown;
    };
    let mut discharging = false;
    for entry in entries.take(128).flatten() {
        let device = entry.path();
        let scope = fs::read_to_string(device.join("scope")).unwrap_or_default();
        if scope.trim() == "Device" {
            continue;
        }
        let kind = fs::read_to_string(device.join("type")).unwrap_or_default();
        let status = |attribute| fs::read_to_string(device.join(attribute)).unwrap_or_default();
        match kind.trim() {
            "Mains" if status("online").trim() == "1" => return PowerSource::Ac,
            "Battery" if status("status").trim() == "Discharging" => discharging = true,
            _ => {}
        }
    }
    if discharging {
        PowerSource::Battery
    } else {
        PowerSource::Unknown
    }
}

fn systemctl_output(args: &[&str]) -> Result<Output, ScheduleError> {
    let mut command = vec!["--user", "--no-pager", "--no-ask-password"];
    command.extend_from_slice(args);
    native_command("systemctl", &command)
}

fn systemctl(args: &[&str]) -> Result<String, ScheduleError> {
    let output = systemctl_output(args)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(command_error(&output))
    }
}

fn native_command(binary: &str, args: &[&str]) -> Result<Output, ScheduleError> {
    for directory in ["/usr/bin", "/bin"] {
        match Command::new(Path::new(directory).join(binary))
            .args(args)
            .env("LC_ALL", "C")
            .output()
        {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            result => return result.map_err(io_error),
        }
    }
    Err(ScheduleError::Unsupported)
}

fn command_error(output: &Output) -> ScheduleError {
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    if stderr.contains("permission denied") || stderr.contains("access denied") {
        ScheduleError::Denied
    } else if stderr.contains("failed to connect to bus") || stderr.contains("not been booted") {
        ScheduleError::Unsupported
    } else {
        ScheduleError::OperationFailed
    }
}

fn io_error(error: io::Error) -> ScheduleError {
    if error.kind() == ErrorKind::PermissionDenied {
        ScheduleError::Denied
    } else {
        ScheduleError::Io(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_keeps_the_executable_and_arguments_literal() {
        let contents = service_file(Path::new("/home/na me/.local/bin/unfalter%$")).unwrap();
        assert!(contents.contains(
            "ExecStart=:\"/home/na me/.local/bin/unfalter%%$\" collect --tier light --scheduled --json"
        ));
        assert!(owned_service(&contents));
    }

    #[test]
    fn last_result_is_absent_until_a_process_exits() {
        assert_eq!(last_exit_code("ExecMainCode=0\nExecMainStatus=0\n"), None);
    }

    #[test]
    fn system_dropins_are_ignored_while_user_dropins_conflict() {
        assert!(!has_user_dropin("DropInPaths=\n"));
        assert!(!has_user_dropin(
            "DropInPaths=/usr/lib/systemd/user/service.d/10-timeout-abort.conf\n"
        ));
        assert!(!has_user_dropin(
            "DropInPaths=/run/systemd/user/service.d/00-default.conf /etc/systemd/user/service.d/site.conf\n"
        ));
        assert!(has_user_dropin(
            "DropInPaths=/usr/lib/systemd/user/service.d/10-timeout-abort.conf /home/user/.config/systemd/user/unfalter-light.service.d/override.conf\n"
        ));
    }
}
