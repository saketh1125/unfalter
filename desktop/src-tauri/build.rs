const COMMANDS: &[&str] = &[
    "refresh_dashboard",
    "save_dashboard",
    "read_memory",
    "open_storage_utility",
    "scan_storage_cleanup",
    "clean_storage",
    "read_processes",
    "end_process",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )?;
    Ok(())
}
