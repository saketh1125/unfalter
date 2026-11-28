use std::mem::size_of;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::PathBuf;

use unfalter_core::recovery::{Intent, TaskIdentity, TaskState};
use windows::Win32::{
    Foundation::{E_ACCESSDENIED, HANDLE, VARIANT_FALSE, VARIANT_TRUE},
    Security::{
        DACL_SECURITY_INFORMATION, GetTokenInformation, OWNER_SECURITY_INFORMATION,
        TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    },
    System::{
        TaskScheduler::{
            IExecAction, ILogonTrigger, IRegisteredTask, TASK_LOGON_INTERACTIVE_TOKEN,
            TASK_RUNLEVEL_LUA, TASK_STATE_DISABLED, TASK_TRIGGER_LOGON,
        },
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};
use windows::core::{BSTR, Interface};

use super::Error;
use crate::scheduler::windows::{current_sid, find_task, principal_matches, with_task_folder};

const FIXTURE_DESCRIPTION: &str = "Unfalter recovery lab fixture v1";

pub(super) fn requester() -> Result<String, Error> {
    let mut token = HANDLE::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0;
    // SAFETY: The token is owned until the fixed-size elevation result has been copied.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(native_error)?;
        let _token = OwnedHandle::from_raw_handle(token.0);
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
        .map_err(native_error)?;
    }
    if elevation.TokenIsElevated != 0 {
        return Err(Error::Denied);
    }
    current_sid().map_err(native_error)
}

pub(super) fn inspect(owner: &str, target: &str) -> Result<TaskState, Error> {
    with_fixture(owner, target, |_, state| Ok(state))
}

pub(super) fn change(intent: &Intent) -> Result<(), Error> {
    with_fixture(
        &intent.requester,
        &intent.before.identity.path,
        |task, live| {
            if live != intent.before {
                return Err(Error::Changed);
            }
            if !intent.is_current(
                &intent.requester,
                time::OffsetDateTime::now_utc().unix_timestamp(),
            ) {
                return Err(Error::Expired);
            }
            let flag = if intent.intended_enabled() {
                VARIANT_TRUE
            } else {
                VARIANT_FALSE
            };
            // SAFETY: This is the just-validated registered task on its current COM apartment.
            unsafe { task.SetEnabled(flag) }.map_err(native_error)
        },
    )
}

fn with_fixture<T>(
    owner: &str,
    target: &str,
    operation: impl FnOnce(&IRegisteredTask, TaskState) -> Result<T, Error>,
) -> Result<T, Error> {
    let name = format!("Unfalter-Recovery-Lab-{owner}");
    let path = format!("\\{name}");
    if path != target {
        return Err(Error::UnsupportedTarget);
    }
    with_task_folder(|folder, _, sid| {
        Ok((|| {
            if sid != owner {
                return Err(Error::Denied);
            }
            let task = find_task(folder, &BSTR::from(name.as_str()))?.ok_or(Error::Missing)?;
            let state = snapshot(&task, owner, path)?;
            operation(&task, state)
        })())
    })?
}

fn snapshot(task: &IRegisteredTask, owner: &str, path: String) -> Result<TaskState, Error> {
    // SAFETY: All COM interfaces remain on their initialized apartment. Out parameters
    // refer to initialized, live Rust storage for the duration of each call.
    unsafe {
        if task.Path().map_err(native_error)? != path.as_str() {
            return Err(Error::UnsupportedTarget);
        }
        let access = task
            .GetSecurityDescriptor(
                (OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION).0 as i32,
            )
            .map_err(native_error)?;
        let access = String::try_from(&access).map_err(|_| Error::UnsupportedTarget)?;
        super::private::verify_task_access(&access, owner)?;

        let definition = task.Definition().map_err(native_error)?;
        let mut description = BSTR::new();
        definition
            .RegistrationInfo()
            .map_err(native_error)?
            .Description(&mut description)
            .map_err(native_error)?;
        if description != FIXTURE_DESCRIPTION {
            return Err(Error::UnsupportedTarget);
        }

        let principal = definition.Principal().map_err(native_error)?;
        let mut user = BSTR::new();
        let mut logon = TASK_LOGON_INTERACTIVE_TOKEN;
        let mut level = TASK_RUNLEVEL_LUA;
        principal.UserId(&mut user).map_err(native_error)?;
        principal.LogonType(&mut logon).map_err(native_error)?;
        principal.RunLevel(&mut level).map_err(native_error)?;
        if !principal_matches(&user, owner)
            || logon != TASK_LOGON_INTERACTIVE_TOKEN
            || level != TASK_RUNLEVEL_LUA
        {
            return Err(Error::UnsupportedTarget);
        }

        let triggers = definition.Triggers().map_err(native_error)?;
        let mut count = 0;
        triggers.Count(&mut count).map_err(native_error)?;
        if count != 1 {
            return Err(Error::UnsupportedTarget);
        }
        let trigger = triggers.get_Item(1).map_err(native_error)?;
        let mut kind = TASK_TRIGGER_LOGON;
        let mut trigger_enabled = VARIANT_FALSE;
        trigger.Type(&mut kind).map_err(native_error)?;
        trigger
            .Enabled(&mut trigger_enabled)
            .map_err(native_error)?;
        let trigger: ILogonTrigger = trigger.cast().map_err(|_| Error::UnsupportedTarget)?;
        let mut trigger_user = BSTR::new();
        trigger.UserId(&mut trigger_user).map_err(native_error)?;
        if kind != TASK_TRIGGER_LOGON
            || trigger_enabled != VARIANT_TRUE
            || !principal_matches(&trigger_user, owner)
        {
            return Err(Error::UnsupportedTarget);
        }

        let actions = definition.Actions().map_err(native_error)?;
        actions.Count(&mut count).map_err(native_error)?;
        if count != 1 {
            return Err(Error::UnsupportedTarget);
        }
        let action: IExecAction = actions
            .get_Item(1)
            .map_err(native_error)?
            .cast()
            .map_err(|_| Error::UnsupportedTarget)?;
        let mut executable = BSTR::new();
        let mut arguments = BSTR::new();
        let mut working_dir = BSTR::new();
        action.Path(&mut executable).map_err(native_error)?;
        action.Arguments(&mut arguments).map_err(native_error)?;
        action
            .WorkingDirectory(&mut working_dir)
            .map_err(native_error)?;
        let executable = String::try_from(&executable).map_err(|_| Error::UnsupportedTarget)?;
        if !arguments.is_empty()
            || !working_dir.is_empty()
            || !executable.eq_ignore_ascii_case(&fixture_executable()?)
        {
            return Err(Error::UnsupportedTarget);
        }

        let enabled = task.Enabled().map_err(native_error)? == VARIANT_TRUE;
        let task_status = task.State().map_err(native_error)?;
        if enabled == (task_status == TASK_STATE_DISABLED) {
            return Err(Error::Changed);
        }
        // Normalize only the flag in the detached definition for stable XML identity.
        definition
            .Settings()
            .map_err(native_error)?
            .SetEnabled(VARIANT_TRUE)
            .map_err(native_error)?;
        let mut xml = BSTR::new();
        definition.XmlText(&mut xml).map_err(native_error)?;
        if xml.is_empty() || xml.len() > 32 * 1024 {
            return Err(Error::UnsupportedTarget);
        }
        let definition = String::try_from(&xml).map_err(|_| Error::UnsupportedTarget)?;
        Ok(TaskState {
            identity: TaskIdentity {
                path,
                owner: owner.to_owned(),
                definition,
                access,
            },
            enabled,
        })
    }
}

fn fixture_executable() -> Result<String, Error> {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buffer = [0u16; 260];
    // SAFETY: The buffer is writable and its capacity is passed in UTF-16 code units.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(Error::Native);
    }
    let directory = String::from_utf16(&buffer[..len]).map_err(|_| Error::Native)?;
    PathBuf::from(directory)
        .join("whoami.exe")
        .into_os_string()
        .into_string()
        .map_err(|_| Error::Native)
}

fn native_error(error: windows::core::Error) -> Error {
    if error.code() == E_ACCESSDENIED {
        Error::Denied
    } else {
        Error::Native
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unfalter_core::recovery::{PLAN_LIFETIME_SECONDS, Readback};

    #[test]
    #[ignore = "requires a disposable native Task Scheduler fixture"]
    fn native_fixture_round_trips_only_the_enabled_flag_and_rejects_expiry() {
        let owner = requester().unwrap();
        let target = std::env::var("UNFALTER_TEST_RECOVERY_TARGET")
            .expect("set the disposable lab fixture path explicitly");
        let before = inspect(&owner, &target).unwrap();
        assert!(before.enabled);
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let expired = Intent::new(
            "0".repeat(32),
            before.clone(),
            None,
            now - PLAN_LIFETIME_SECONDS,
        )
        .unwrap();
        assert!(matches!(change(&expired), Err(Error::Expired)));
        assert_eq!(inspect(&owner, &target).unwrap(), before);

        let apply = Intent::new("a".repeat(32), before.clone(), None, now).unwrap();
        change(&apply).unwrap();
        let after = inspect(&owner, &target).unwrap();
        assert_eq!(apply.reconcile(Some(&after)), Readback::Verified);

        let undo = Intent::new("b".repeat(32), after, Some(apply.id), now).unwrap();
        change(&undo).unwrap();
        assert_eq!(inspect(&owner, &target).unwrap(), before);
    }
}
