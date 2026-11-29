use std::io;

use tauri::{WebviewWindow, async_runtime::spawn_blocking};
use tauri_plugin_dialog::DialogExt;
use unfalter_cli::dashboard::battery::{
    BatteryPowerSample, SleepStudySave, sample_power, save_sleepstudy, sleepstudy_availability,
};

#[tauri::command]
pub(super) async fn sample_battery_power() -> Result<BatteryPowerSample, &'static str> {
    spawn_blocking(sample_power)
        .await
        .map_err(|_| "The battery power reading could not finish.")
}

#[tauri::command]
pub(super) async fn save_sleepstudy_report(
    window: WebviewWindow,
) -> Result<SleepStudySave, &'static str> {
    spawn_blocking(move || {
        match sleepstudy_availability().map_err(|error| error.kind()) {
            Err(io::ErrorKind::Unsupported) => return Ok(SleepStudySave::Unsupported),
            Err(io::ErrorKind::PermissionDenied) => {
                return Ok(SleepStudySave::AdministratorRequired);
            }
            Err(_) => return Err("Windows could not check whether SleepStudy is available."),
            Ok(()) => {}
        }
        let Some(path) = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Save Windows SleepStudy report")
            .set_file_name("sleepstudy-report.html")
            .add_filter("HTML report", &["html"])
            .blocking_save_file()
        else {
            return Ok(SleepStudySave::Cancelled);
        };
        let mut path = path
            .into_path()
            .map_err(|_| "Choose a local file for the report.")?;
        if path.extension().is_none() {
            path.set_extension("html");
        }
        save_sleepstudy(&path).map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => "That file already exists. Choose another name.",
            io::ErrorKind::PermissionDenied => {
                "Windows could not write there. Choose another folder."
            }
            io::ErrorKind::InvalidInput => "Choose a local file with an .html extension.",
            io::ErrorKind::TimedOut => "Windows did not finish generating SleepStudy in time.",
            _ => "Windows could not generate or save the SleepStudy report.",
        })?;
        Ok(SleepStudySave::Saved {
            file_name: path
                .file_name()
                .ok_or("Choose a report filename.")?
                .to_string_lossy()
                .into_owned(),
        })
    })
    .await
    .map_err(|_| "The SleepStudy report could not be saved.")?
}
