use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

pub mod folder_usage;
#[cfg(target_os = "linux")]
#[path = "cleanup/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "cleanup/windows.rs"]
mod platform;

const MAX_FILES: usize = 25_000;
const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 12;
const SCAN_LIMIT: Duration = Duration::from_secs(12);
const APPLY_LIMIT: Duration = Duration::from_secs(30);
const EXPIRY: Duration = Duration::from_secs(300);
const MIN_AGE: Duration = Duration::from_secs(24 * 3600);

/// Estimated logical bytes and file counts from one bounded scan.
#[derive(Clone, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct CleanupPreview {
    pub groups: Vec<CleanupGroup>,
    pub truncated: bool,
    pub recovery_paths: Vec<String>,
}

/// A supported class of disposable files.
#[derive(Clone, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct CleanupGroup {
    pub id: String,
    pub label: String,
    pub description: String,
    pub observed_bytes: u64,
    pub observed_files: u64,
    pub bytes: u64,
    pub files: u64,
}

/// Logical bytes removed and counts of completed and skipped entries.
#[derive(Default, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct CleanupOutcome {
    pub bytes_removed: u64,
    pub files_removed: u64,
    pub files_skipped: u64,
    pub recovery_paths: Vec<String>,
    pub system_free_before_bytes: Option<u64>,
    pub system_free_after_bytes: Option<u64>,
}

fn system_free_bytes() -> Option<u64> {
    let volume = crate::platform::system_volume().ok()?;
    (volume.capacity_bytes > 0 && volume.available_bytes <= volume.capacity_bytes)
        .then_some(volume.available_bytes)
}

#[derive(Debug, Eq, PartialEq)]
struct Stamp {
    device: u64,
    identity: u64,
    modified: SystemTime,
    changed: Option<(i64, i64)>,
    bytes: u64,
    links: u64,
}

struct Candidate {
    group: usize,
    base: PathBuf,
    directory: PathBuf,
    name: std::ffi::OsString,
    stamp: Stamp,
    #[cfg(target_os = "linux")]
    parent_identity: platform::DirectoryIdentity,
}

/// A private set of scanned paths and identities. Only the grouped totals are exposed.
pub struct CleanupPlan {
    preview: CleanupPreview,
    created: Instant,
    home: PathBuf,
    candidates: Vec<Candidate>,
}

impl CleanupPlan {
    /// Return the summary that may be shown before a user authorizes cleanup.
    pub fn display(&self) -> &CleanupPreview {
        &self.preview
    }
}

struct Category {
    group: CleanupGroup,
    directories: Vec<PathBuf>,
}

fn category(id: &str, label: &str, description: &str, directories: Vec<PathBuf>) -> Category {
    Category {
        group: CleanupGroup {
            id: id.into(),
            label: label.into(),
            description: description.into(),
            observed_bytes: 0,
            observed_files: 0,
            bytes: 0,
            files: 0,
        },
        directories,
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn categories() -> Vec<Category> {
    #[cfg(windows)]
    let mut groups = vec![category(
        "temp",
        "Temporary files",
        "Files at least one day old in the current Windows user's Temp folder.",
        vec!["AppData/Local/Temp".into()],
    )];
    #[cfg(target_os = "linux")]
    let mut groups = vec![category(
        "thumbnails",
        "Thumbnail cache",
        "Discardable image previews in the current user's thumbnail cache.",
        vec![".cache/thumbnails".into()],
    )];
    #[cfg(windows)]
    let browser_roots = [
        (
            "chrome",
            "Google Chrome cache",
            "AppData/Local/Google/Chrome/User Data",
        ),
        (
            "edge",
            "Microsoft Edge cache",
            "AppData/Local/Microsoft/Edge/User Data",
        ),
        (
            "brave",
            "Brave cache",
            "AppData/Local/BraveSoftware/Brave-Browser/User Data",
        ),
        (
            "chromium",
            "Chromium cache",
            "AppData/Local/Chromium/User Data",
        ),
    ];
    #[cfg(target_os = "linux")]
    let browser_roots = [
        ("chrome", "Google Chrome cache", ".cache/google-chrome"),
        ("edge", "Microsoft Edge cache", ".cache/microsoft-edge"),
        ("brave", "Brave cache", ".cache/BraveSoftware/Brave-Browser"),
        ("chromium", "Chromium cache", ".cache/chromium"),
    ];
    for (id, label, base) in browser_roots {
        let mut browser_caches = Vec::new();
        for profile in std::iter::once("Default".to_owned())
            .chain((1..=20).map(|index| format!("Profile {index}")))
        {
            for cache in ["Cache", "Code Cache", "GPUCache"] {
                browser_caches.push(Path::new(base).join(&profile).join(cache));
            }
        }
        groups.push(category(
            id,
            label,
            "Disposable browser cache files. Close the browser before cleaning.",
            browser_caches,
        ));
    }
    #[cfg(windows)]
    let application_base = Path::new("AppData/Roaming");
    #[cfg(target_os = "linux")]
    let application_base = Path::new(".config");
    for (id, label, application) in [
        ("code", "VS Code cache", "Code"),
        ("code-insiders", "VS Code Insiders cache", "Code - Insiders"),
        ("vscodium", "VSCodium cache", "VSCodium"),
        ("cursor", "Cursor cache", "Cursor"),
        ("windsurf", "Windsurf cache", "Windsurf"),
        ("discord", "Discord cache", "discord"),
        ("slack", "Slack cache", "Slack"),
    ] {
        let root = application_base.join(application);
        let caches = ["Cache", "Code Cache", "GPUCache"].map(|cache| root.join(cache));
        groups.push(category(
            id,
            label,
            "Disposable application cache files. Close the app before cleaning.",
            caches.into(),
        ));
    }
    #[cfg(windows)]
    let (npm, pip): (&str, [PathBuf; 2]) = (
        "AppData/Local/npm-cache/_cacache",
        [
            "AppData/Local/pip/Cache/http-v2".into(),
            "AppData/Local/pip/Cache/wheels".into(),
        ],
    );
    #[cfg(target_os = "linux")]
    let (npm, pip): (&str, [PathBuf; 2]) = (
        ".npm/_cacache",
        [".cache/pip/http-v2".into(), ".cache/pip/wheels".into()],
    );
    groups.push(category(
        "npm",
        "npm download cache",
        "Close active npm installs before cleaning.",
        vec![npm.into()],
    ));
    groups.push(category(
        "pip",
        "pip download cache",
        "Close active pip installs before cleaning.",
        pip.into(),
    ));
    groups
}

/// Scan supported per-user temporary and cache folders without modifying them.
pub fn scan_cleanup() -> io::Result<CleanupPlan> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        scan_from(platform::profile()?, categories())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(any(windows, target_os = "linux"))]
fn scan_from(home: PathBuf, categories: Vec<Category>) -> io::Result<CleanupPlan> {
    let anchor = platform::Directory::anchor(&home)?;
    let mut scan = Scan {
        deadline: Instant::now() + SCAN_LIMIT,
        cutoff: SystemTime::now()
            .checked_sub(MIN_AGE)
            .ok_or(io::ErrorKind::InvalidData)?,
        entries: 0,
        candidates: Vec::new(),
        truncated: false,
        recovery_paths: Vec::new(),
    };
    #[cfg(target_os = "linux")]
    scan.scan_profile_recovery(&anchor);
    let mut groups = Vec::with_capacity(categories.len());
    for category in categories {
        let mut group = category.group;
        let start = scan.candidates.len();
        for base in category.directories {
            if scan.limit_reached() {
                break;
            }
            match anchor.open_folder(&base) {
                Ok(folder) => {
                    scan.visit(&folder, &base, Path::new(""), groups.len(), &mut group, 0)
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => scan.truncated = true,
            }
        }
        for candidate in &scan.candidates[start..] {
            group.bytes = group.bytes.saturating_add(candidate.stamp.bytes);
            group.files += 1;
        }
        groups.push(group);
    }
    Ok(CleanupPlan {
        preview: CleanupPreview {
            groups,
            truncated: scan.truncated,
            recovery_paths: scan.recovery_paths,
        },
        created: Instant::now(),
        home,
        candidates: scan.candidates,
    })
}

#[cfg(any(windows, target_os = "linux"))]
struct Scan {
    deadline: Instant,
    cutoff: SystemTime,
    entries: usize,
    candidates: Vec<Candidate>,
    truncated: bool,
    recovery_paths: Vec<String>,
}

#[cfg(any(windows, target_os = "linux"))]
impl Scan {
    #[cfg(target_os = "linux")]
    fn scan_profile_recovery(&mut self, profile: &platform::Directory) {
        let result = profile.visit_names(|name| {
            if self.limit_reached() {
                return false;
            }
            self.entries += 1;
            self.observe_recovery(profile, name);
            true
        });
        self.truncated |= result.is_err();
    }

    #[cfg(target_os = "linux")]
    fn observe_recovery(&mut self, directory: &platform::Directory, name: &OsStr) -> bool {
        if !name
            .as_encoded_bytes()
            .starts_with(platform::RECOVERY_PREFIX.as_bytes())
        {
            return false;
        }
        match directory.recovery_path(name) {
            Ok(Some(path)) if self.recovery_paths.len() < 100 => self.recovery_paths.push(path),
            Ok(None) => {}
            _ => self.truncated = true,
        }
        true
    }

    fn limit_reached(&mut self) -> bool {
        let over_limit = self.entries >= MAX_ENTRIES
            || self.candidates.len() >= MAX_FILES
            || Instant::now() >= self.deadline;
        self.truncated |= over_limit;
        over_limit
    }

    fn visit(
        &mut self,
        directory: &platform::Directory,
        base: &Path,
        relative: &Path,
        group: usize,
        summary: &mut CleanupGroup,
        depth: usize,
    ) {
        #[cfg(target_os = "linux")]
        let parent_identity = match directory.identity() {
            Ok(identity) => identity,
            Err(_) => {
                self.truncated = true;
                return;
            }
        };
        let mut inaccessible = false;
        let listed = directory.visit_names(|name| {
            if self.limit_reached() {
                return false;
            }
            self.entries += 1;
            #[cfg(target_os = "linux")]
            if self.observe_recovery(directory, name) {
                return true;
            }
            if let Ok(Some(stamp)) = directory.file_stamp(name) {
                summary.observed_bytes = summary.observed_bytes.saturating_add(stamp.bytes);
                summary.observed_files += 1;
                if stamp.links == 1 && stamp.modified <= self.cutoff {
                    self.candidates.push(Candidate {
                        group,
                        base: base.to_owned(),
                        directory: relative.to_owned(),
                        name: name.to_owned(),
                        stamp,
                        #[cfg(target_os = "linux")]
                        parent_identity,
                    });
                }
            } else {
                match directory.open_folder(Path::new(name)) {
                    Ok(child) if depth < MAX_DEPTH => {
                        self.visit(
                            &child,
                            base,
                            &relative.join(name),
                            group,
                            summary,
                            depth + 1,
                        );
                    }
                    Ok(_) => self.truncated = true,
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                        inaccessible = true;
                    }
                    Err(_) => {}
                }
            }
            true
        });
        self.truncated |= listed.is_err() || inaccessible;
    }
}

/// Permanently remove eligible files from selected groups in the exact recent preview.
pub fn apply_cleanup(plan: CleanupPlan, groups: &[String]) -> io::Result<CleanupOutcome> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let home = platform::profile()?;
        apply_from(plan, groups, &home)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (plan, groups);
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn apply_from(plan: CleanupPlan, groups: &[String], home: &Path) -> io::Result<CleanupOutcome> {
    if plan.created.elapsed() >= EXPIRY || plan.home != home {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Cleanup preview expired.",
        ));
    }
    if groups.is_empty()
        || groups.iter().any(|id| {
            !plan
                .preview
                .groups
                .iter()
                .any(|category| category.id == *id)
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid cleanup selection.",
        ));
    }
    let anchor = platform::Directory::anchor(home)?;
    let deadline = Instant::now() + APPLY_LIMIT;
    let mut outcome = CleanupOutcome {
        system_free_before_bytes: system_free_bytes(),
        ..CleanupOutcome::default()
    };
    for candidate in plan.candidates {
        if !groups.contains(&plan.preview.groups[candidate.group].id) {
            continue;
        }
        let scoped = candidate.base.join(&candidate.directory);
        #[cfg(windows)]
        let removed = Instant::now() < deadline
            && anchor
                .open_folder(&scoped)
                .and_then(|folder| folder.remove(&candidate.name, &candidate.stamp))
                .unwrap_or(false);
        #[cfg(target_os = "linux")]
        let removed = if Instant::now() < deadline && outcome.recovery_paths.is_empty() {
            match anchor.open_folder(&scoped).and_then(|folder| {
                folder.remove(
                    home,
                    &scoped,
                    candidate.parent_identity,
                    &candidate.name,
                    &candidate.stamp,
                )
            }) {
                Ok(platform::Removal::Removed) => true,
                Ok(platform::Removal::Retained(path)) => {
                    outcome.recovery_paths.push(path);
                    false
                }
                Ok(platform::Removal::Skipped) | Err(_) => false,
            }
        } else {
            false
        };
        if removed {
            outcome.files_removed += 1;
            outcome.bytes_removed = outcome.bytes_removed.saturating_add(candidate.stamp.bytes);
        } else {
            outcome.files_skipped += 1;
        }
    }
    outcome.system_free_after_bytes = system_free_bytes();
    Ok(outcome)
}

fn valid_name(name: &OsStr) -> bool {
    use std::path::Component;
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(value)) if value == name)
        && components.next().is_none()
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use std::fs::{self, File, FileTimes};
    use std::time::UNIX_EPOCH;

    use super::*;

    fn old_file(path: &Path, contents: &[u8]) -> io::Result<()> {
        fs::write(path, contents)?;
        File::options().write(true).open(path)?.set_times(
            FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000)),
        )
    }

    #[test]
    fn removes_only_selected_unchanged_old_regular_files() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let target = home.path().join("cache");
        let other = home.path().join("other");
        fs::create_dir(&target)?;
        fs::create_dir(&other)?;
        old_file(&target.join("stale"), b"old")?;
        old_file(&target.join("replaced"), b"old")?;
        old_file(&other.join("untouched"), b"do not remove")?;
        fs::write(target.join("fresh"), b"fresh")?;
        fs::hard_link(other.join("untouched"), target.join("hardlink"))?;
        #[cfg(target_os = "linux")]
        std::os::unix::fs::symlink(&other, target.join("redirect"))?;

        let plan = scan_from(
            home.path().to_owned(),
            vec![
                category("test", "Test cache", "", vec!["cache".into()]),
                category("other", "Other cache", "", vec!["other".into()]),
            ],
        )?;
        let preview = plan.display();
        assert_eq!(preview.groups[0].files, 2);
        assert_eq!(preview.groups[0].bytes, 6);
        assert_eq!(preview.groups[0].observed_files, 4);
        assert_eq!(preview.groups[0].observed_bytes, 24);

        fs::write(target.join("replaced"), b"new content")?;
        let result = apply_from(plan, &["test".into()], home.path())?;
        assert_eq!(result.files_removed, 1);
        assert_eq!(result.bytes_removed, 3);
        assert_eq!(result.files_skipped, 1);
        assert!(!target.join("stale").exists());
        assert_eq!(fs::read(target.join("replaced"))?, b"new content");
        assert!(target.join("fresh").exists());
        assert!(target.join("hardlink").exists());
        assert!(other.join("untouched").exists());
        Ok(())
    }
}
