use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::{from_mut, from_ref, null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use unfalter_core::baseline::{PowerState, TemperatureReading};
use unfalter_core::{BatteryReading, BatteryUnit, Probe, ProbeError, Quality, VolumeReading};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW,
    CM_Get_Device_Interface_ListW, CR_ACCESS_DENIED, CR_BUFFER_SMALL, CR_CALL_NOT_IMPLEMENTED,
    CR_SUCCESS,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED,
    ERROR_PRIVILEGE_NOT_HELD, ERROR_SUCCESS, FILETIME, GENERIC_READ, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Power::{
    BATTERY_CAPACITY_RELATIVE, BATTERY_CHARGING, BATTERY_DISCHARGING, BATTERY_INFORMATION,
    BATTERY_POWER_ON_LINE, BATTERY_QUERY_INFORMATION, BATTERY_STATUS, BATTERY_TAG_INVALID,
    BATTERY_UNKNOWN_CAPACITY, BATTERY_WAIT_STATUS, BatteryInformation, GUID_DEVICE_BATTERY,
    GetSystemPowerStatus, IOCTL_BATTERY_QUERY_INFORMATION, IOCTL_BATTERY_QUERY_STATUS,
    IOCTL_BATTERY_QUERY_TAG, PowerGetActiveScheme, SYSTEM_POWER_STATUS,
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
use windows_sys::core::GUID;

use crate::dashboard::BatteryDetail;
use crate::dashboard::battery::windows_watts;

pub(super) const VOLUME_SOURCE: &str = "windows.get_disk_free_space_ex";
pub(super) const BATTERY_SOURCE: &str = "windows.battery_class";
pub(super) const OS_FAMILY: &str = "windows";

const GUID_MAX_POWER_SAVINGS: GUID = GUID::from_u128(0xa1841308_3541_4fab_bc81_f71556f20b4a);
const GUID_TYPICAL_POWER_SAVINGS: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
const GUID_MIN_POWER_SAVINGS: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);

const MAX_PATH_UNITS: usize = 32_768;
const MAX_BATTERY_INTERFACES: usize = 128;

pub(crate) fn volume() -> Probe<VolumeReading> {
    let mut directory = vec![0u16; MAX_PATH_UNITS];
    // SAFETY: the buffer has the given writable length in UTF-16 code units.
    let length =
        unsafe { GetSystemWindowsDirectoryW(directory.as_mut_ptr(), directory.len() as u32) }
            as usize;
    if length == 0 {
        return Err(win32_error(
            last_error(),
            "could not find the Windows directory",
        ));
    }
    if length >= directory.len() || directory[length] != 0 {
        return Err(ProbeError::new(
            Quality::Invalid,
            "invalid Windows directory",
        ));
    }

    let mut available_bytes = 0;
    let mut capacity_bytes = 0;
    // SAFETY: the directory is NUL-terminated and both outputs are writable u64s.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            directory.as_ptr(),
            &mut available_bytes,
            &mut capacity_bytes,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(win32_error(
            last_error(),
            "could not read system volume capacity",
        ));
    }
    Ok(VolumeReading {
        available_bytes,
        capacity_bytes,
    })
}

pub(super) fn batteries() -> Vec<Probe<BatteryReading>> {
    enumerate_batteries(|handle, tag| normalize_capacity(query_battery_info(handle, tag)?))
}

pub(super) fn battery_details() -> Vec<Probe<BatteryDetail>> {
    enumerate_batteries(read_battery_detail)
}

pub(super) fn battery_power() -> Vec<Probe<Option<f64>>> {
    enumerate_batteries(|handle, tag| {
        let info = query_battery_info(handle, tag)?;
        if info.Capabilities & BATTERY_CAPACITY_RELATIVE != 0 {
            return Ok(None);
        }
        Ok(power_watts(query_battery_status(handle, tag)?))
    })
}

fn power_watts(status: BATTERY_STATUS) -> Option<f64> {
    let active = status.PowerState & (BATTERY_CHARGING | BATTERY_DISCHARGING) != 0;
    windows_watts(
        status.Rate,
        status.PowerState & BATTERY_POWER_ON_LINE != 0 && !active,
    )
}

fn enumerate_batteries<T>(read: impl Fn(HANDLE, u32) -> Probe<T>) -> Vec<Probe<T>> {
    let paths = match battery_paths() {
        Ok(paths) => paths,
        Err(error) => return vec![Err(error)],
    };
    let mut interfaces = Vec::new();
    for path in paths.split_inclusive(|unit| *unit == 0) {
        if path == [0] {
            break;
        }
        if path.last() != Some(&0) {
            return vec![Err(ProbeError::new(
                Quality::Invalid,
                "invalid battery interface list",
            ))];
        }
        if interfaces.len() == MAX_BATTERY_INTERFACES {
            return vec![Err(ProbeError::new(
                Quality::Unavailable,
                "too many battery interfaces",
            ))];
        }
        interfaces.push(path);
    }
    interfaces.sort_unstable();

    let readings: Vec<_> = interfaces
        .into_iter()
        .filter_map(|path| match with_battery(path, &read) {
            Ok(Some(reading)) => Some(Ok(reading)),
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        })
        .collect();
    if readings.is_empty() {
        return vec![Err(ProbeError::new(Quality::Absent, "no battery detected"))];
    }
    readings
}

fn battery_paths() -> Probe<Vec<u16>> {
    const FLAGS: u32 = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
    for _ in 0..3 {
        let mut length = 0;
        // SAFETY: length is writable, the GUID is valid, and NULL selects every device.
        let status = unsafe {
            CM_Get_Device_Interface_List_SizeW(&mut length, &GUID_DEVICE_BATTERY, null(), FLAGS)
        };
        if status != CR_SUCCESS {
            return Err(enumeration_error(status));
        }
        if length == 0 {
            return Err(ProbeError::new(
                Quality::Invalid,
                "invalid battery interface list",
            ));
        }
        if length as usize > MAX_PATH_UNITS {
            return Err(ProbeError::new(
                Quality::Unavailable,
                "battery interface list too large",
            ));
        }

        let mut paths = vec![0; length as usize];
        // SAFETY: this buffer has the given writable length in UTF-16 code units.
        let status = unsafe {
            CM_Get_Device_Interface_ListW(
                &GUID_DEVICE_BATTERY,
                null(),
                paths.as_mut_ptr(),
                length,
                FLAGS,
            )
        };
        match status {
            CR_SUCCESS => return Ok(paths),
            CR_BUFFER_SMALL => continue, // The set grew after its size was queried.
            _ => return Err(enumeration_error(status)),
        }
    }
    Err(ProbeError::new(
        Quality::Unavailable,
        "battery interface list changed",
    ))
}

fn with_battery<T>(path: &[u16], read: &impl Fn(HANDLE, u32) -> Probe<T>) -> Probe<Option<T>> {
    if path.last() != Some(&0) {
        return Err(ProbeError::new(
            Quality::Invalid,
            "invalid battery interface path",
        ));
    }
    // SAFETY: the interface path is NUL-terminated, and optional pointers are NULL.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(win32_error(
            last_error(),
            "could not open battery interface",
        ));
    }
    // SAFETY: CreateFileW returned a new owned handle, closed once by OwnedHandle.
    let _owned_handle = unsafe { OwnedHandle::from_raw_handle(handle) };

    let mut tag = BATTERY_TAG_INVALID;
    // SAFETY: this IOCTL takes a u32 wait time and writes a u32 tag.
    match unsafe { query(handle, IOCTL_BATTERY_QUERY_TAG, &0u32, &mut tag) } {
        Err(QueryError::Native(ERROR_FILE_NOT_FOUND)) => return Ok(None),
        result => result.map_err(|error| error.probe("could not read battery tag"))?,
    }
    if tag == BATTERY_TAG_INVALID {
        return Err(ProbeError::new(Quality::Invalid, "invalid battery tag"));
    }

    read(handle, tag).map(Some)
}

fn query_battery_info(handle: HANDLE, tag: u32) -> Probe<BATTERY_INFORMATION> {
    let request = BATTERY_QUERY_INFORMATION {
        BatteryTag: tag,
        InformationLevel: BatteryInformation,
        AtRate: 0,
    };
    let mut info = BATTERY_INFORMATION::default();
    // SAFETY: BatteryInformation takes this request and writes a BATTERY_INFORMATION.
    unsafe { query(handle, IOCTL_BATTERY_QUERY_INFORMATION, &request, &mut info) }
        .map_err(|error| error.probe("could not read battery capacity"))?;

    Ok(info)
}

fn query_battery_status(handle: HANDLE, tag: u32) -> Probe<BATTERY_STATUS> {
    let mut status = BATTERY_STATUS::default();
    let request = BATTERY_WAIT_STATUS {
        BatteryTag: tag,
        ..BATTERY_WAIT_STATUS::default()
    };
    // SAFETY: The live battery handle is synchronous. This IOCTL writes a BATTERY_STATUS.
    unsafe { query(handle, IOCTL_BATTERY_QUERY_STATUS, &request, &mut status) }
        .map_err(|error| error.probe("could not read battery status"))?;
    Ok(status)
}

fn read_battery_detail(handle: HANDLE, tag: u32) -> Probe<BatteryDetail> {
    let status = query_battery_status(handle, tag);
    let has_status = status.is_ok();
    let status = status.unwrap_or_default();
    let info = match query_battery_info(handle, tag) {
        Ok(info) => Some(info),
        Err(_) if has_status => None,
        Err(error) => return Err(error),
    };
    let charge_percent = info
        .filter(|info| {
            has_status
                && status.Capacity != BATTERY_UNKNOWN_CAPACITY
                && ![0, BATTERY_UNKNOWN_CAPACITY].contains(&info.FullChargedCapacity)
        })
        .map(|info| {
            (f64::from(status.Capacity) / f64::from(info.FullChargedCapacity) * 100.0).min(100.0)
        });
    let state = if !has_status {
        None
    } else if status.PowerState & BATTERY_CHARGING != 0 {
        Some("Charging")
    } else if status.PowerState & BATTERY_DISCHARGING != 0 {
        Some("Discharging")
    } else if status.PowerState & BATTERY_POWER_ON_LINE != 0 {
        Some(if charge_percent == Some(100.0) {
            "Full"
        } else {
            "Not charging"
        })
    } else {
        None
    };
    // A zero cycle count is ambiguous on Windows, which uses it for unsupported counters.
    let cycles = info.and_then(|info| (info.CycleCount != 0).then_some(u64::from(info.CycleCount)));
    let capacity = info.and_then(|info| normalize_capacity(info).ok());
    Ok(BatteryDetail::from_readings(
        capacity,
        charge_percent,
        cycles,
        state,
    ))
}

fn normalize_capacity(info: BATTERY_INFORMATION) -> Probe<BatteryReading> {
    if [info.DesignedCapacity, info.FullChargedCapacity].contains(&BATTERY_UNKNOWN_CAPACITY) {
        return Err(ProbeError::new(
            Quality::Unavailable,
            "battery capacity is unknown",
        ));
    }
    let unit = if info.Capabilities & BATTERY_CAPACITY_RELATIVE != 0 {
        BatteryUnit::Relative
    } else {
        BatteryUnit::MilliwattHours
    };
    Ok(BatteryReading {
        full_charge: u64::from(info.FullChargedCapacity),
        design: u64::from(info.DesignedCapacity),
        unit,
    })
}

enum QueryError {
    Native(u32),
    ShortResponse,
}

impl QueryError {
    fn probe(self, reason: &'static str) -> ProbeError {
        match self {
            Self::Native(code) => win32_error(code, reason),
            Self::ShortResponse => ProbeError::new(Quality::Invalid, reason),
        }
    }
}

// SAFETY: `handle` must be live and synchronous, and `I` and `O` must match the
// IOCTL's fixed-size buffers. `O` must allow every bit pattern returned by the driver.
unsafe fn query<I, O>(
    handle: HANDLE,
    code: u32,
    input: &I,
    output: &mut O,
) -> Result<(), QueryError> {
    let output_size = size_of::<O>() as u32;
    let mut returned = 0;
    // SAFETY: the caller upholds the IOCTL contract. Both buffers live through this call.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            code,
            from_ref(input).cast(),
            size_of::<I>() as u32,
            from_mut(output).cast(),
            output_size,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(QueryError::Native(last_error()));
    }
    if returned != output_size {
        return Err(QueryError::ShortResponse);
    }
    Ok(())
}

fn last_error() -> u32 {
    // SAFETY: GetLastError reads the calling thread's error value without taking pointers.
    unsafe { GetLastError() }
}

fn enumeration_error(status: u32) -> ProbeError {
    let quality = match status {
        CR_ACCESS_DENIED => Quality::Denied,
        CR_CALL_NOT_IMPLEMENTED => Quality::Unsupported,
        _ => Quality::Unavailable,
    };
    ProbeError::new(quality, "could not enumerate battery interfaces")
}

fn win32_error(code: u32, reason: &'static str) -> ProbeError {
    let quality = match code {
        ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD => Quality::Denied,
        ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED => Quality::Unsupported,
        _ => Quality::Unavailable,
    };
    ProbeError::new(quality, reason)
}

#[derive(Clone, Debug)]
pub(super) struct CpuSample {
    sys_idle: u64,
    sys_kernel: u64,
    sys_user: u64,
    proc_kernel: u64,
    proc_user: u64,
}

static OS_CANCELLED: AtomicBool = AtomicBool::new(false);

pub(super) struct Guard {
    active: bool,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: Removes the static handler registered when this guard was constructed.
            unsafe {
                let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), 0);
            }
        }
    }
}

unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> i32 {
    if matches!(
        ctrl_type,
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT
    ) {
        OS_CANCELLED.store(true, Ordering::SeqCst);
        1
    } else {
        0
    }
}

pub(super) fn install_cancel_guard(_flag: Arc<AtomicBool>) -> Guard {
    OS_CANCELLED.store(false, Ordering::SeqCst);
    // SAFETY: `console_ctrl_handler` is a valid extern "system" callback that only touches an AtomicBool.
    let installed = unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), 1) } != 0;
    Guard { active: installed }
}

pub(super) fn os_cancel_requested() -> bool {
    OS_CANCELLED.load(Ordering::Relaxed)
}

pub(super) fn os_version() -> String {
    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\0"
        .encode_utf16()
        .collect();
    let build_name: Vec<u16> = "CurrentBuildNumber\0".encode_utf16().collect();
    let ubr_name: Vec<u16> = "UBR\0".encode_utf16().collect();
    let mut build_buf = [0u16; 64];
    let mut build_bytes = (build_buf.len() * size_of::<u16>()) as u32;
    // SAFETY: Buffers are properly sized and NUL-terminated UTF-16 strings.
    let build_status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            build_name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            build_buf.as_mut_ptr().cast(),
            &mut build_bytes,
        )
    };
    if build_status != ERROR_SUCCESS {
        return "Windows".into();
    }
    let units = (build_bytes as usize / size_of::<u16>()).min(build_buf.len());
    let nul = build_buf[..units]
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(units);
    let build = String::from_utf16_lossy(&build_buf[..nul]);
    let build_num: u32 = build.trim().parse().unwrap_or(0);
    let product = if build_num >= 22000 {
        "Windows 11"
    } else {
        "Windows"
    };

    let mut ubr = 0u32;
    let mut ubr_bytes = size_of::<u32>() as u32;
    // SAFETY: `ubr` is a writable u32 and `ubr_bytes` matches its size.
    let ubr_status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            ubr_name.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            from_mut(&mut ubr).cast(),
            &mut ubr_bytes,
        )
    };
    if ubr_status == ERROR_SUCCESS {
        format!("{product} build {build}.{ubr}")
    } else {
        format!("{product} build {build}")
    }
}

pub(crate) fn windows_power_status() -> Option<SYSTEM_POWER_STATUS> {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is initialized and writable.
    (unsafe { GetSystemPowerStatus(&mut status) } != 0).then_some(status)
}

pub(super) fn power_and_profile() -> (PowerState, String) {
    let status = windows_power_status();
    let power = match status.map(|status| status.ACLineStatus) {
        Some(0) => PowerState::Battery,
        Some(1) => PowerState::Ac,
        _ => PowerState::Unknown,
    };
    if status.is_some_and(|status| status.SystemStatusFlag & 1 != 0) {
        return (power, "battery_saver".into());
    }
    let mut scheme_ptr: *mut GUID = null_mut();
    // SAFETY: `PowerGetActiveScheme` allocates a GUID via LocalAlloc when returning ERROR_SUCCESS.
    let scheme_err = unsafe { PowerGetActiveScheme(null_mut(), &mut scheme_ptr) };
    let profile = if scheme_err == ERROR_SUCCESS && !scheme_ptr.is_null() {
        // SAFETY: `scheme_ptr` is valid until freed with `LocalFree`.
        let scheme = unsafe { *scheme_ptr };
        // SAFETY: Frees the LocalAlloc buffer returned by `PowerGetActiveScheme`.
        unsafe { LocalFree(scheme_ptr.cast()) };
        if guid_eq(&scheme, &GUID_MAX_POWER_SAVINGS) {
            "power_saver"
        } else if guid_eq(&scheme, &GUID_TYPICAL_POWER_SAVINGS) {
            "balanced"
        } else if guid_eq(&scheme, &GUID_MIN_POWER_SAVINGS) {
            "performance"
        } else {
            "custom"
        }
    } else {
        "unknown"
    };
    (power, profile.into())
}

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

pub(super) fn temperature() -> TemperatureReading {
    TemperatureReading::missing(
        Quality::Unsupported,
        "windows.thermal",
        "no_unprivileged_thermal_source",
    )
}

pub(super) fn sample_cpu_times() -> Option<CpuSample> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: All three FILETIME pointers are valid writable storage.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut p_kernel = FILETIME::default();
    let mut p_user = FILETIME::default();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for the current process.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut p_kernel,
            &mut p_user,
        )
    } == 0
    {
        return None;
    }
    Some(CpuSample {
        sys_idle: filetime_u64(idle),
        sys_kernel: filetime_u64(kernel),
        sys_user: filetime_u64(user),
        proc_kernel: filetime_u64(p_kernel),
        proc_user: filetime_u64(p_user),
    })
}

pub(super) fn external_cpu_busy(before: &CpuSample, after: &CpuSample) -> Option<f64> {
    let sys_idle_d = after.sys_idle.saturating_sub(before.sys_idle);
    let sys_kernel_d = after.sys_kernel.saturating_sub(before.sys_kernel);
    let sys_user_d = after.sys_user.saturating_sub(before.sys_user);
    let sys_total = sys_kernel_d.saturating_add(sys_user_d);
    if sys_total == 0 {
        return None;
    }
    let sys_busy = sys_kernel_d
        .saturating_sub(sys_idle_d)
        .saturating_add(sys_user_d);
    let proc_busy = after
        .proc_kernel
        .saturating_sub(before.proc_kernel)
        .saturating_add(after.proc_user.saturating_sub(before.proc_user));
    let external = sys_busy.saturating_sub(proc_busy);
    Some((external as f64 / sys_total as f64).clamp(0.0, 1.0))
}

fn filetime_u64(ft: FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_power_preserves_direction_and_excludes_unknown_rates() {
        let mut status = BATTERY_STATUS {
            Rate: -8_250,
            PowerState: BATTERY_DISCHARGING,
            ..BATTERY_STATUS::default()
        };
        assert_eq!(power_watts(status), Some(-8.25));
        status.Rate = windows_sys::Win32::System::Power::BATTERY_UNKNOWN_RATE as i32;
        assert_eq!(power_watts(status), None);
        status.Rate = 0;
        assert_eq!(power_watts(status), None);
        status.PowerState = BATTERY_POWER_ON_LINE;
        assert_eq!(power_watts(status), Some(0.0));
    }

    #[test]
    fn normalizes_the_capacity_pair_and_preserves_relative_units() {
        let mut native = BATTERY_INFORMATION {
            DesignedCapacity: 60_000,
            FullChargedCapacity: 48_000,
            ..BATTERY_INFORMATION::default()
        };
        let reading = normalize_capacity(native).expect("energy capacities");
        assert_eq!((reading.design, reading.full_charge), (60_000, 48_000));
        assert!(matches!(reading.unit, BatteryUnit::MilliwattHours));

        native.Capabilities = BATTERY_CAPACITY_RELATIVE;
        let reading = normalize_capacity(native).expect("relative capacities");
        assert!(matches!(reading.unit, BatteryUnit::Relative));

        native.FullChargedCapacity = BATTERY_UNKNOWN_CAPACITY;
        assert!(normalize_capacity(native).is_err());
    }
}
