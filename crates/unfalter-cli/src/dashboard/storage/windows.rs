use std::mem::{offset_of, size_of};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW,
    CM_Get_Device_Interface_ListW, CR_BUFFER_SMALL, CR_SUCCESS,
};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    BusTypeFileBackedVirtual, BusTypeNvme, BusTypeSpaces, BusTypeVirtual, CreateFileW,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, DEVICE_TRIM_DESCRIPTOR, DISK_GEOMETRY_EX,
    GUID_DEVINTERFACE_DISK, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_STORAGE_QUERY_PROPERTY,
    NVMeDataTypeLogPage, PropertyStandardQuery, ProtocolTypeNvme, STORAGE_DEVICE_DESCRIPTOR,
    STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY, STORAGE_PROTOCOL_DATA_DESCRIPTOR,
    STORAGE_PROTOCOL_SPECIFIC_DATA, StorageDeviceProperty, StorageDeviceProtocolSpecificProperty,
    StorageDeviceSeekPenaltyProperty, StorageDeviceTrimProperty,
};

use super::{DriveDetail, StorageSnapshot};

pub(super) const SOURCE: &str = "windows.storage_ioctl";
const MAX_INTERFACE_CHARS: usize = 32_768;
const MAX_DRIVES: usize = 32;
const NVME_LOG_PAGE_HEALTH_INFO: u32 = 2;
const NVME_HEALTH_LOG_SIZE: usize = 512;

pub(super) fn probe(deadline: Instant) -> StorageSnapshot {
    let Some(paths) = interfaces() else {
        return StorageSnapshot::unavailable(SOURCE);
    };
    let mut paths: Vec<_> = paths
        .split_inclusive(|value| *value == 0)
        .take_while(|path| path.len() > 1 && path.last() == Some(&0))
        .take(MAX_DRIVES + 1)
        .collect();
    paths.sort_unstable();
    let mut complete = paths.len() <= MAX_DRIVES;
    let mut drives = Vec::new();
    for (index, path) in paths.into_iter().take(MAX_DRIVES).enumerate() {
        if deadline.saturating_duration_since(Instant::now()) < Duration::from_millis(150) {
            complete = false;
            break;
        }
        drives.push(read_drive(path, index + 1));
    }
    StorageSnapshot::from_drives(drives, SOURCE, complete)
}

fn interfaces() -> Option<Vec<u16>> {
    const FLAGS: u32 = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
    for _ in 0..3 {
        let mut length = 0;
        // SAFETY: length is writable, the disk interface GUID is valid, and NULL lists all devices.
        let status = unsafe {
            CM_Get_Device_Interface_List_SizeW(&mut length, &GUID_DEVINTERFACE_DISK, null(), FLAGS)
        };
        if status != CR_SUCCESS || !(1..=MAX_INTERFACE_CHARS).contains(&(length as usize)) {
            return None;
        }
        let mut paths = vec![0; length as usize];
        // SAFETY: paths has exactly length writable UTF-16 elements.
        let status = unsafe {
            CM_Get_Device_Interface_ListW(
                &GUID_DEVINTERFACE_DISK,
                null(),
                paths.as_mut_ptr(),
                length,
                FLAGS,
            )
        };
        match status {
            CR_SUCCESS => return Some(paths),
            CR_BUFFER_SMALL => continue,
            _ => return None,
        }
    }
    None
}

fn read_drive(path: &[u16], index: usize) -> DriveDetail {
    let mut drive = DriveDetail::new(format!("drive-{index}"), format!("Drive {index}"));
    // SAFETY: path is terminated by NUL and the optional pointers are NULL. Desired access 0
    // permits property queries; no disk data or write access is requested.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return drive;
    }
    // SAFETY: CreateFileW supplied a new owned handle. OwnedHandle closes it once.
    let _owned = unsafe { OwnedHandle::from_raw_handle(handle) };

    let mut descriptor = [0; 4_096];
    let bus = property(handle, StorageDeviceProperty, &mut descriptor).and_then(|bytes| {
        if let Some(name) = model_name(bytes) {
            drive.name = name;
        }
        le_u32(bytes, offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType)).map(|value| value as i32)
    });

    let mut geometry = [0; 256];
    drive.capacity_bytes = ioctl(handle, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut geometry)
        .and_then(|bytes| bytes_at::<8>(bytes, offset_of!(DISK_GEOMETRY_EX, DiskSize)))
        .and_then(|raw| u64::try_from(i64::from_le_bytes(raw)).ok());

    if matches!(bus, Some(value) if [BusTypeVirtual, BusTypeFileBackedVirtual, BusTypeSpaces].contains(&value))
    {
        return drive;
    }

    let mut seek = [0; size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()];
    drive.kind =
        match property(handle, StorageDeviceSeekPenaltyProperty, &mut seek).and_then(|bytes| {
            descriptor_flag(
                bytes,
                offset_of!(DEVICE_SEEK_PENALTY_DESCRIPTOR, IncursSeekPenalty),
            )
        }) {
            Some(true) => "hdd",
            Some(false) => "ssd",
            None => "unknown",
        };

    let mut trim = [0; size_of::<DEVICE_TRIM_DESCRIPTOR>()];
    drive.trim_supported = property(handle, StorageDeviceTrimProperty, &mut trim)
        .and_then(|bytes| descriptor_flag(bytes, offset_of!(DEVICE_TRIM_DESCRIPTOR, TrimEnabled)));

    if bus == Some(BusTypeNvme) {
        let mut buffer = [0; size_of::<STORAGE_PROTOCOL_DATA_DESCRIPTOR>() + NVME_HEALTH_LOG_SIZE];
        if let Some(log) = nvme_log(handle, &mut buffer) {
            apply_nvme(&mut drive, log);
        }
    }
    drive
}

fn model_name(bytes: &[u8]) -> Option<String> {
    let offset = le_u32(
        bytes,
        offset_of!(STORAGE_DEVICE_DESCRIPTOR, ProductIdOffset),
    )? as usize;
    if offset < offset_of!(STORAGE_DEVICE_DESCRIPTOR, RawDeviceProperties) {
        return None;
    }
    let text = bytes.get(offset..)?.split(|byte| *byte == 0).next()?;
    let model = String::from_utf8_lossy(text);
    let model: String = model
        .trim()
        .chars()
        .take(96)
        .filter(|ch| !ch.is_control())
        .collect();
    (!model.is_empty()).then_some(model)
}

fn descriptor_flag(bytes: &[u8], offset: usize) -> Option<bool> {
    if le_u32(bytes, 4)? as usize <= offset {
        return None;
    }
    match bytes.get(offset) {
        Some(0) => Some(false),
        Some(1) => Some(true),
        _ => None,
    }
}

fn property(handle: HANDLE, id: STORAGE_PROPERTY_ID, output: &mut [u8]) -> Option<&[u8]> {
    let mut query = [0; size_of::<STORAGE_PROPERTY_QUERY>()];
    query[..4].copy_from_slice(&id.to_le_bytes());
    query[4..8].copy_from_slice(&PropertyStandardQuery.to_le_bytes());
    ioctl(handle, IOCTL_STORAGE_QUERY_PROPERTY, &query, output)
}

fn ioctl<'a>(handle: HANDLE, code: u32, input: &[u8], output: &'a mut [u8]) -> Option<&'a [u8]> {
    let mut returned = 0;
    let input_ptr = if input.is_empty() {
        null()
    } else {
        input.as_ptr().cast()
    };
    // SAFETY: the handle remains open and both buffers have the given lengths. This is synchronous.
    let result = unsafe {
        DeviceIoControl(
            handle,
            code,
            input_ptr,
            input.len() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if result == 0 {
        return None;
    }
    output.get(..returned as usize)
}

fn nvme_log(handle: HANDLE, buffer: &mut [u8]) -> Option<&[u8]> {
    const HEADER: usize = size_of::<STORAGE_PROTOCOL_DATA_DESCRIPTOR>();
    const PROTOCOL: usize = offset_of!(STORAGE_PROTOCOL_DATA_DESCRIPTOR, ProtocolSpecificData);
    const DATA_SIZE: usize = size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>();
    for (offset, value) in [
        (0, StorageDeviceProtocolSpecificProperty as u32),
        (4, PropertyStandardQuery as u32),
        (
            PROTOCOL + offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolType),
            ProtocolTypeNvme as u32,
        ),
        (
            PROTOCOL + offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, DataType),
            NVMeDataTypeLogPage as u32,
        ),
        (
            PROTOCOL + offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataRequestValue),
            NVME_LOG_PAGE_HEALTH_INFO,
        ),
        (
            PROTOCOL + offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataOffset),
            DATA_SIZE as u32,
        ),
        (
            PROTOCOL + offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataLength),
            NVME_HEALTH_LOG_SIZE as u32,
        ),
    ] {
        buffer[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    let mut returned = 0;
    let ptr = buffer.as_mut_ptr();
    // SAFETY: this buffered IOCTL supports one input/output buffer; ptr is valid for that length.
    let result = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            ptr.cast(),
            buffer.len() as u32,
            ptr.cast(),
            buffer.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    let bytes = buffer.get(..returned as usize)?;
    if result == 0 || le_u32(bytes, 0)? as usize != HEADER || le_u32(bytes, 4)? as usize != HEADER {
        return None;
    }
    let data = bytes.get(PROTOCOL..)?;
    let offset = le_u32(
        data,
        offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataOffset),
    )? as usize;
    let length = le_u32(
        data,
        offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataLength),
    )? as usize;
    if offset < DATA_SIZE || length < NVME_HEALTH_LOG_SIZE {
        return None;
    }
    data.get(offset..offset.checked_add(NVME_HEALTH_LOG_SIZE)?)
}

fn apply_nvme(drive: &mut DriveDetail, log: &[u8]) {
    let Some(flags) = log.first() else {
        return;
    };
    drive.health = Some(
        if *flags == 0 {
            "No NVMe critical warning"
        } else {
            "NVMe critical warning"
        }
        .into(),
    );
    drive.temperature_c = bytes_at::<2>(log, 1)
        .map(u16::from_le_bytes)
        .filter(|kelvin| *kelvin != 0)
        .map(|kelvin| i64::from(kelvin) - 273);
    drive.wear_percent = log.get(5).copied().map(u64::from);
    drive.power_cycles = nvme_counter(log, 112);
    drive.power_on_hours = nvme_counter(log, 128);
}

fn nvme_counter(data: &[u8], offset: usize) -> Option<u64> {
    u64::try_from(u128::from_le_bytes(bytes_at::<16>(data, offset)?)).ok()
}

fn le_u32(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes_at::<4>(data, offset)?))
}

fn bytes_at<const N: usize>(data: &[u8], offset: usize) -> Option<[u8; N]> {
    data.get(offset..offset.checked_add(N)?)?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvme_health_log_uses_the_documented_counters() {
        let mut log = [0; NVME_HEALTH_LOG_SIZE];
        log[0] = 1;
        log[1..3].copy_from_slice(&313u16.to_le_bytes());
        log[5] = 14;
        log[112..128].copy_from_slice(&8u128.to_le_bytes());
        log[128..144].copy_from_slice(&1399u128.to_le_bytes());
        let mut drive = DriveDetail::new("fixture".into(), "Fixture".into());
        apply_nvme(&mut drive, &log);
        assert_eq!(drive.health.as_deref(), Some("NVMe critical warning"));
        assert_eq!(drive.temperature_c, Some(40));
        assert_eq!(drive.wear_percent, Some(14));
        assert_eq!(drive.power_cycles, Some(8));
        assert_eq!(drive.power_on_hours, Some(1399));
    }
}
