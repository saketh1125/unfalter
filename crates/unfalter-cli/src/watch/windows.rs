use std::io::{self, ErrorKind};
use std::mem::size_of;

use unfalter_core::{Probe, ProbeError, Quality};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

pub(super) const METRIC_ID: &str = "windows.memory.available_bytes";
pub(super) const SOURCE: &str = "windows.global_memory_status_ex";
pub(super) const LABEL: &str = "Available physical memory";
pub(super) const UNIT: &str = "bytes";
pub(super) const INTERVAL_SECONDS: Option<u8> = None;

pub(super) fn sample() -> Probe<f64> {
    physical_memory().map(|(_, available)| available as f64)
}

pub(crate) fn physical_memory() -> Probe<(u64, u64)> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: status is writable, initialized storage with the required structure size.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        let error = io::Error::last_os_error();
        let quality = match error.kind() {
            ErrorKind::PermissionDenied => Quality::Denied,
            ErrorKind::Unsupported => Quality::Unsupported,
            _ => Quality::Unavailable,
        };
        return Err(ProbeError::new(quality, "global_memory_status_ex_failed"));
    }

    memory_counts(status.ullTotalPhys, status.ullAvailPhys)
}

fn memory_counts(total: u64, available: u64) -> Probe<(u64, u64)> {
    // JSON numbers in this observation model are f64 and preserve integers through 8 PiB.
    if total == 0 || available > total || total > (1 << 53) {
        return Err(ProbeError::new(Quality::Invalid, "invalid_physical_memory"));
    }
    Ok((total, available))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_native_physical_memory_counts() {
        assert_eq!(memory_counts(100, 42).unwrap(), (100, 42));
        assert_eq!(memory_counts(100, 0).unwrap(), (100, 0));
        assert_eq!(memory_counts(0, 0).unwrap_err().quality, Quality::Invalid);
        assert_eq!(
            memory_counts(100, 101).unwrap_err().quality,
            Quality::Invalid
        );
        assert_eq!(
            memory_counts(u64::MAX, u64::MAX).unwrap_err().quality,
            Quality::Invalid
        );
    }
}
