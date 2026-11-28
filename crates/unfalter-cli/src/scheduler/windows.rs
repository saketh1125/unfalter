use std::{io, mem::size_of, os::windows::io::FromRawHandle, path::Path};

use windows::{
    Win32::{
        Foundation::{
            E_ACCESSDENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_FILE_NOT_FOUND,
            ERROR_PATH_NOT_FOUND, HANDLE, HLOCAL, LocalFree, REGDB_E_CLASSNOTREG,
            RPC_E_CHANGED_MODE, SCHED_E_SERVICE_NOT_INSTALLED, SCHED_S_TASK_HAS_NOT_RUN,
            VARIANT_FALSE, VARIANT_TRUE,
        },
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, LookupAccountNameW, PSID,
            SECURITY_MAX_SID_SIZE, SID_NAME_USE, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
            RemoteDesktop::{
                ProcessIdToSessionId, WTS_CONNECTSTATE_CLASS, WTSActive, WTSConnectState,
                WTSFreeMemory, WTSQuerySessionInformationW,
            },
            TaskScheduler::{
                IExecAction, IRegisteredTask, ITaskFolder, ITaskService, TASK_CREATE,
                TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_LUA, TaskScheduler,
            },
            Threading::{GetCurrentProcess, OpenProcessToken},
            Variant::VARIANT,
        },
    },
    core::{BSTR, Error, Interface, PCWSTR, PWSTR},
};

use super::{JobState, JobStatus, PowerSource, ScheduleError};

const TASK_DESCRIPTION: &str = "Unfalter scheduled light collection (managed by Unfalter)";
const ARGUMENTS: &str = "collect --tier light --scheduled --json";

pub(super) fn status() -> Result<JobStatus, ScheduleError> {
    with_task_folder(|folder, name, sid| {
        let Some(task) = find_task(folder, name)? else {
            return Ok(JobStatus {
                state: JobState::Absent,
                last_result: None,
            });
        };
        owned_action(&task, sid)?;
        // SAFETY: The registered task is used on its initialized COM thread.
        let (enabled, last_result) = unsafe { (task.Enabled(), task.LastTaskResult()) };
        Ok(JobStatus {
            state: if enabled.map_err(schedule_error)? == VARIANT_FALSE {
                JobState::Disabled
            } else {
                JobState::Enabled
            },
            last_result: last_result
                .ok()
                .filter(|code| *code != SCHED_S_TASK_HAS_NOT_RUN.0),
        })
    })
}

pub(super) fn enable(executable: &Path, start_boundary: &str) -> Result<(), ScheduleError> {
    let executable = executable.to_str().ok_or_else(|| {
        ScheduleError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Task executable path is not Unicode",
        ))
    })?;
    with_task_folder(|folder, name, sid| {
        if let Some(task) = find_task(folder, name)? {
            return enable_existing(&task, executable, sid);
        }
        let xml = task_xml(executable, start_boundary, sid);
        let empty = VARIANT::default();
        // SAFETY: The folder and input strings stay valid for the duration of the call.
        let result = unsafe {
            folder.RegisterTask(
                name,
                &BSTR::from(xml),
                TASK_CREATE.0,
                &empty,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )
        };
        match result {
            Ok(_) => Ok(()),
            Err(error)
                if [
                    ERROR_ALREADY_EXISTS.to_hresult(),
                    ERROR_FILE_EXISTS.to_hresult(),
                ]
                .contains(&error.code()) =>
            {
                let task = find_task(folder, name)?.ok_or(ScheduleError::Conflict)?;
                enable_existing(&task, executable, sid)
            }
            Err(error) => Err(schedule_error(error)),
        }
    })
}

fn enable_existing(
    task: &IRegisteredTask,
    executable: &str,
    sid: &str,
) -> Result<(), ScheduleError> {
    let action = owned_action(task, sid)?;
    let mut path = BSTR::new();
    // SAFETY: The output BSTR and the COM objects remain valid on the initialized thread.
    unsafe {
        action.Path(&mut path).map_err(schedule_error)?;
        if path != executable {
            return Err(ScheduleError::Conflict);
        }
        if task.Enabled().map_err(schedule_error)? == VARIANT_FALSE {
            task.SetEnabled(VARIANT_TRUE).map_err(schedule_error)?;
        }
    }
    Ok(())
}

pub(super) fn disable() -> Result<(), ScheduleError> {
    with_task_folder(|folder, name, sid| {
        let Some(task) = find_task(folder, name)? else {
            return Ok(());
        };
        owned_action(&task, sid)?;
        // SAFETY: The COM folder belongs to the initialized thread and the task name is valid.
        match unsafe { folder.DeleteTask(name, 0) } {
            Ok(()) => Ok(()),
            Err(error) if task_missing(&error) => Ok(()),
            Err(error) => Err(schedule_error(error)),
        }
    })
}

pub(super) fn power_for_session() -> Result<Option<PowerSource>, ScheduleError> {
    let mut session_id = 0;
    let mut state = PWSTR::null();
    let mut size = 0;
    let mut power = SYSTEM_POWER_STATUS::default();
    // SAFETY: Each API writes into initialized output storage. The session buffer is
    // type-checked by information class and size, then freed with WTSFreeMemory.
    unsafe {
        ProcessIdToSessionId(std::process::id(), &mut session_id).map_err(schedule_error)?;
        if session_id == 0 {
            return Ok(None);
        }
        if WTSQuerySessionInformationW(None, session_id, WTSConnectState, &mut state, &mut size)
            .is_err()
        {
            return Ok(None);
        }
        let active = !state.is_null()
            && size as usize == size_of::<WTS_CONNECTSTATE_CLASS>()
            && state.0.cast::<WTS_CONNECTSTATE_CLASS>().read_unaligned() == WTSActive;
        WTSFreeMemory(state.0.cast());
        if !active {
            return Ok(None);
        }
        if GetSystemPowerStatus(&mut power).is_err() {
            return Ok(Some(PowerSource::Unknown));
        }
    }
    Ok(Some(match power.ACLineStatus {
        0 => PowerSource::Battery,
        1 => PowerSource::Ac,
        _ => PowerSource::Unknown,
    }))
}

pub(crate) fn with_task_folder<T>(
    operation: impl FnOnce(&ITaskFolder, &BSTR, &str) -> Result<T, ScheduleError>,
) -> Result<T, ScheduleError> {
    let sid = current_sid().map_err(schedule_error)?;
    let name = BSTR::from(format!("Unfalter-Light-{sid}"));
    struct ComThread(bool);
    impl Drop for ComThread {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Balances this thread's successful CoInitializeEx call.
                unsafe { CoUninitialize() };
            }
        }
    }

    // SAFETY: The apartment guard lives until all local COM interfaces have been released.
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_MULTITHREADED);
        if initialized != RPC_E_CHANGED_MODE {
            initialized.ok().map_err(schedule_error)?;
        }
        let _apartment = ComThread(initialized.is_ok());
        let service: ITaskService =
            CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER).map_err(schedule_error)?;
        let empty = VARIANT::default();
        service
            .Connect(&empty, &empty, &empty, &empty)
            .map_err(schedule_error)?;
        let folder = service
            .GetFolder(&BSTR::from("\\"))
            .map_err(schedule_error)?;
        operation(&folder, &name, &sid)
    }
}

pub(crate) fn find_task(
    folder: &ITaskFolder,
    name: &BSTR,
) -> Result<Option<IRegisteredTask>, ScheduleError> {
    // SAFETY: The COM folder lives on the initialized thread.
    match unsafe { folder.GetTask(name) } {
        Ok(task) => Ok(Some(task)),
        Err(error) if task_missing(&error) => Ok(None),
        Err(error) => Err(schedule_error(error)),
    }
}

fn owned_action(task: &IRegisteredTask, sid: &str) -> Result<IExecAction, ScheduleError> {
    // SAFETY: The COM objects are used on the initialized thread and output pointers
    // refer to initialized values whose storage lasts until the calls return.
    unsafe {
        let definition = task.Definition().map_err(schedule_error)?;
        let mut description = BSTR::new();
        definition
            .RegistrationInfo()
            .map_err(schedule_error)?
            .Description(&mut description)
            .map_err(schedule_error)?;
        if description != TASK_DESCRIPTION {
            return Err(ScheduleError::Conflict);
        }
        let principal = definition.Principal().map_err(schedule_error)?;
        let mut user = BSTR::new();
        let mut logon = TASK_LOGON_INTERACTIVE_TOKEN;
        let mut level = TASK_RUNLEVEL_LUA;
        principal.UserId(&mut user).map_err(schedule_error)?;
        principal.LogonType(&mut logon).map_err(schedule_error)?;
        principal.RunLevel(&mut level).map_err(schedule_error)?;
        let actions = definition.Actions().map_err(schedule_error)?;
        let mut count = 0;
        actions.Count(&mut count).map_err(schedule_error)?;
        if !principal_matches(&user, sid)
            || logon != TASK_LOGON_INTERACTIVE_TOKEN
            || level != TASK_RUNLEVEL_LUA
            || count != 1
        {
            return Err(ScheduleError::Conflict);
        }
        let action: IExecAction = actions
            .get_Item(1)
            .map_err(schedule_error)?
            .cast()
            .map_err(|_| ScheduleError::Conflict)?;
        let mut arguments = BSTR::new();
        action.Arguments(&mut arguments).map_err(schedule_error)?;
        if arguments != ARGUMENTS {
            return Err(ScheduleError::Conflict);
        }
        Ok(action)
    }
}

pub(crate) fn principal_matches(user: &BSTR, expected_sid: &str) -> bool {
    if user == expected_sid {
        return true;
    }
    if user.is_empty() || user.contains(&0) {
        return false;
    }

    // Task Scheduler can return a normalized account name even when given a SID.
    let mut sid_buffer = [0usize; (SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>())];
    let sid = PSID(sid_buffer.as_mut_ptr().cast());
    let mut sid_len = SECURITY_MAX_SID_SIZE;
    let mut domain = [0u16; 256];
    let mut domain_len = domain.len() as u32;
    let mut sid_type = SID_NAME_USE::default();
    // SAFETY: The BSTR remains alive and terminated. The aligned SID and domain buffers
    // have the supplied capacities and are used only after the native lookup succeeds.
    unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR(user.as_ptr()),
            Some(sid),
            &mut sid_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut sid_type,
        )
        .and_then(|()| sid_string(sid))
        .is_ok_and(|resolved| resolved == expected_sid)
    }
}

pub(crate) fn current_sid() -> windows::core::Result<String> {
    let mut token = HANDLE::default();
    // Allocate aligned space for both the TOKEN_USER header and the trailing SID.
    let buffer_size = size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize;
    let mut buffer = [0usize;
        (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>())];
    let mut returned = 0;
    // SAFETY: The process token handle is uniquely owned after OpenProcessToken.
    // The aligned buffer owns the token information until its SID has been copied.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let _token = std::os::windows::io::OwnedHandle::from_raw_handle(token.0);
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            buffer_size as u32,
            &mut returned,
        )?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        sid_string(user.User.Sid)
    }
}

// SAFETY: The caller supplies a valid SID that stays alive until conversion returns.
unsafe fn sid_string(sid: PSID) -> windows::core::Result<String> {
    let mut value = PWSTR::null();
    // SAFETY: Conversion returns a terminated string owned by the caller until LocalFree.
    unsafe {
        ConvertSidToStringSidW(sid, &mut value)?;
        let result = value.to_string();
        let _ = LocalFree(Some(HLOCAL(value.0.cast())));
        result.map_err(Into::into)
    }
}

fn task_missing(error: &Error) -> bool {
    [
        ERROR_FILE_NOT_FOUND.to_hresult(),
        ERROR_PATH_NOT_FOUND.to_hresult(),
    ]
    .contains(&error.code())
}

fn schedule_error(error: Error) -> ScheduleError {
    match error.code() {
        E_ACCESSDENIED => ScheduleError::Denied,
        REGDB_E_CLASSNOTREG | SCHED_E_SERVICE_NOT_INSTALLED => ScheduleError::Unsupported,
        _ => ScheduleError::OperationFailed,
    }
}

fn task_xml(executable: &str, start_boundary: &str, sid: &str) -> String {
    let command = escape_xml(executable);
    let start = escape_xml(start_boundary);
    format!(
        r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>{TASK_DESCRIPTION}</Description></RegistrationInfo>
  <Triggers>
    <TimeTrigger>
      <StartBoundary>{start}</StartBoundary>
      <Repetition><Interval>PT5M</Interval></Repetition>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="User">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>false</StartWhenAvailable>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT15S</ExecutionTimeLimit>
  </Settings>
  <Actions Context="User">
    <Exec><Command>{command}</Command><Arguments>{ARGUMENTS}</Arguments></Exec>
  </Actions>
</Task>"#
    )
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::task_xml;

    #[test]
    fn task_command_is_escaped_as_xml_text_and_kept_separate_from_arguments() {
        let xml = task_xml(
            r"C:\\space & name\\unfalter.exe",
            "2026-11-28T08:00:00Z",
            "S-1-5-21-9",
        );
        assert!(xml.contains(r"<Command>C:\\space &amp; name\\unfalter.exe</Command><Arguments>collect --tier light --scheduled --json</Arguments>"));
    }
}
