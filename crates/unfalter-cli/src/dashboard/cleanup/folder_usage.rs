use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;

use serde::Serialize;

#[cfg(any(windows, target_os = "linux"))]
use {
    super::platform::Directory,
    std::time::{Duration, Instant},
};

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct FolderUsage {
    pub folder: String,
    pub logical_bytes: u64,
    pub files: u64,
    pub incomplete: bool,
    pub compared: bool,
    pub rows: Vec<FolderUsageRow>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct FolderUsageRow {
    pub name: String,
    pub logical_bytes: u64,
    pub files: u64,
    pub bytes_change: Option<i64>,
}

#[derive(Default)]
struct Totals {
    bytes: u64,
    files: u64,
}

/// Read-only counts keyed by native entry names so lossy display names never affect comparisons.
#[derive(Default)]
pub struct FolderUsageScan {
    entries: BTreeMap<Option<OsString>, Totals>,
    incomplete: bool,
}

impl FolderUsageScan {
    pub fn report(&self, folder: &Path, previous: Option<&Self>) -> FolderUsage {
        let previous = previous.filter(|prior| !self.incomplete && !prior.incomplete);
        let mut rows: Vec<_> = self
            .entries
            .iter()
            .map(|(name, current)| {
                row(
                    name.as_deref(),
                    current,
                    previous.map(|prior| prior.entries.get(name).map_or(0, |old| old.bytes)),
                )
            })
            .collect();
        if let Some(previous) = previous {
            rows.extend(
                previous
                    .entries
                    .iter()
                    .filter(|(name, _)| !self.entries.contains_key(*name))
                    .map(|(name, old)| row(name.as_deref(), &Totals::default(), Some(old.bytes))),
            );
        }
        rows.sort_unstable_by(|left, right| {
            right
                .logical_bytes
                .max(right.bytes_change.unwrap_or(0).unsigned_abs())
                .cmp(
                    &left
                        .logical_bytes
                        .max(left.bytes_change.unwrap_or(0).unsigned_abs()),
                )
                .then_with(|| left.name.cmp(&right.name))
        });
        rows.truncate(32);
        FolderUsage {
            folder: folder.to_string_lossy().into_owned(),
            logical_bytes: self
                .entries
                .values()
                .fold(0u64, |bytes, total| bytes.saturating_add(total.bytes)),
            files: self
                .entries
                .values()
                .fold(0u64, |files, total| files.saturating_add(total.files)),
            incomplete: self.incomplete,
            compared: previous.is_some(),
            rows,
        }
    }
}

fn row(name: Option<&OsStr>, current: &Totals, previous_bytes: Option<u64>) -> FolderUsageRow {
    FolderUsageRow {
        name: name.map_or_else(
            || "Files in this folder".into(),
            |name| name.to_string_lossy().into_owned(),
        ),
        logical_bytes: current.bytes,
        files: current.files,
        bytes_change: previous_bytes.and_then(|previous| {
            i64::try_from(i128::from(current.bytes) - i128::from(previous)).ok()
        }),
    }
}

/// Scan a user-selected local folder without traversing links or crossing child mounts.
pub fn scan_folder_usage(path: &Path) -> io::Result<FolderUsageScan> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let directory = Directory::anchor(path)?;
        let mut scan = FolderUsageScan::default();
        let mut budget = Budget {
            remaining: 50_000,
            deadline: Instant::now() + Duration::from_secs(8),
            incomplete: false,
        };
        let result = directory.visit_names(|name| {
            if !budget.take() || scan.entries.len() >= 4096 {
                budget.incomplete = true;
                return false;
            }
            if let Ok(Some(stamp)) = directory.file_stamp(name) {
                add(scan.entries.entry(None).or_default(), stamp.bytes);
            } else if let Some(child) = budget.child(&directory, name) {
                let mut totals = Totals::default();
                budget.visit(&child, 1, &mut totals);
                scan.entries.insert(Some(name.to_owned()), totals);
            }
            true
        });
        scan.incomplete = budget.incomplete || result.is_err();
        Ok(scan)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = path;
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(any(windows, target_os = "linux"))]
struct Budget {
    remaining: usize,
    deadline: Instant,
    incomplete: bool,
}

#[cfg(any(windows, target_os = "linux"))]
impl Budget {
    fn take(&mut self) -> bool {
        if self.remaining == 0 || Instant::now() >= self.deadline {
            self.incomplete = true;
            return false;
        }
        self.remaining -= 1;
        true
    }

    fn child(&mut self, directory: &Directory, name: &OsStr) -> Option<Directory> {
        match directory.open_folder(Path::new(name)) {
            Ok(child) => Some(child),
            Err(error) => {
                if !matches!(
                    error.kind(),
                    io::ErrorKind::NotADirectory | io::ErrorKind::Unsupported
                ) {
                    #[cfg(target_os = "linux")]
                    if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::EXDEV)) {
                        return None;
                    }
                    self.incomplete = true;
                }
                None
            }
        }
    }

    fn visit(&mut self, directory: &Directory, depth: usize, totals: &mut Totals) {
        let listed = directory.visit_names(|name| {
            if !self.take() {
                return false;
            }
            if let Ok(Some(stamp)) = directory.file_stamp(name) {
                add(totals, stamp.bytes);
            } else if let Some(child) = self.child(directory, name) {
                if depth < 16 {
                    self.visit(&child, depth + 1, totals);
                } else {
                    self.incomplete = true;
                }
            }
            true
        });
        self.incomplete |= listed.is_err();
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn add(total: &mut Totals, bytes: u64) {
    total.bytes = total.bytes.saturating_add(bytes);
    total.files = total.files.saturating_add(1);
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    fn compares_selected_folder_sizes_and_never_reports_partial_growth() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        std::fs::create_dir(root.join("cache"))?;
        std::fs::write(root.join("cache").join("data"), b"123")?;
        std::fs::write(root.join("standalone"), b"1234567")?;
        let before = scan_folder_usage(root)?;
        std::fs::write(root.join("cache").join("data"), b"12345")?;
        let mut after = scan_folder_usage(root)?;
        let report = after.report(root, Some(&before));
        assert_eq!(report.logical_bytes, 12);
        assert!(report.compared);
        assert_eq!(
            report
                .rows
                .iter()
                .find(|row| row.name == "cache")
                .unwrap()
                .bytes_change,
            Some(2)
        );
        after.incomplete = true;
        assert!(!after.report(root, Some(&before)).compared);
        Ok(())
    }
}
