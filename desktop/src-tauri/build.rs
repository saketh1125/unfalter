const COMMANDS: &[&str] = &[
    "refresh_dashboard",
    "save_dashboard",
    "read_memory",
    "open_storage_utility",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )?;
    Ok(())
}
