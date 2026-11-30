use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde::Serialize;
use unfalter_core::baseline::PowerState;
use unfalter_core::{BatteryReading, BatteryUnit, Quality};

use crate::platform;

mod sleepstudy;
pub use sleepstudy::{SleepStudySave, save_sleepstudy, sleepstudy_availability};

static POWER_PROBE_ACTIVE: AtomicBool = AtomicBool::new(false);

/// An on-demand reading of current battery power from the native driver.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct BatteryPowerSample {
    pub batteries: Vec<BatteryPowerReading>,
    pub source: &'static str,
    pub coverage: &'static str,
}

/// Charging is positive, discharging is negative, and an unknown rate is `None`.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct BatteryPowerReading {
    pub id: String,
    pub watts: Option<f64>,
}

/// Read battery power for this instant, without keeping a history.
pub fn sample_power() -> BatteryPowerSample {
    let probe = super::start_probe(&POWER_PROBE_ACTIVE, read_power);
    super::read_probe(probe, Instant::now() + Duration::from_secs(5)).unwrap_or(
        BatteryPowerSample {
            batteries: Vec::new(),
            source: "probe_deadline",
            coverage: "unavailable",
        },
    )
}

fn read_power() -> BatteryPowerSample {
    let (source, readings) = platform::battery_power();
    let mut batteries = Vec::new();
    let mut error = false;
    for (index, reading) in readings.into_iter().enumerate() {
        match reading {
            Ok(watts) => batteries.push(BatteryPowerReading {
                id: format!("battery-{}", index + 1),
                watts,
            }),
            Err(problem) if problem.quality != Quality::Absent => error = true,
            Err(_) => {}
        }
    }
    let has_rate = batteries.iter().any(|reading| reading.watts.is_some());
    #[cfg(windows)]
    if !has_rate
        && let Some(system) = system_battery_power()
        && (system.coverage != "absent" || batteries.is_empty())
    {
        return system;
    }
    let coverage = if batteries.is_empty() && !error {
        "absent"
    } else if !has_rate {
        "unavailable"
    } else if error || batteries.iter().any(|reading| reading.watts.is_none()) {
        "partial"
    } else {
        "complete"
    };
    BatteryPowerSample {
        batteries,
        source,
        coverage,
    }
}

#[cfg(windows)]
fn system_battery_power() -> Option<BatteryPowerSample> {
    use std::ptr::{from_mut, null};

    use windows_sys::Win32::System::Power::{
        CallNtPowerInformation, SYSTEM_BATTERY_STATE, SystemBatteryState,
    };

    let mut state = SYSTEM_BATTERY_STATE::default();
    // SAFETY: This read-only request takes no input and receives a writable fixed-size structure.
    let result = unsafe {
        CallNtPowerInformation(
            SystemBatteryState,
            null(),
            0,
            from_mut(&mut state).cast(),
            size_of::<SYSTEM_BATTERY_STATE>() as u32,
        )
    };
    if result != 0 {
        return None;
    }
    let source = "windows.system_battery_state";
    if !state.BatteryPresent {
        return Some(BatteryPowerSample {
            batteries: Vec::new(),
            source,
            coverage: "absent",
        });
    }
    let watts = windows_watts(
        state.Rate as i32,
        state.AcOnLine && !state.Charging && !state.Discharging,
    )?;
    Some(BatteryPowerSample {
        batteries: vec![BatteryPowerReading {
            id: "system-battery".into(),
            watts: Some(watts),
        }],
        source,
        coverage: "complete",
    })
}

#[cfg(windows)]
pub(crate) fn windows_watts(rate: i32, idle_on_ac: bool) -> Option<f64> {
    use windows_sys::Win32::System::Power::BATTERY_UNKNOWN_RATE;

    (rate != BATTERY_UNKNOWN_RATE as i32 && (rate != 0 || idle_on_ac))
        .then_some(f64::from(rate) / 1000.0)
}

/// Current battery readings and their availability on this machine.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct BatterySnapshot {
    pub batteries: Vec<BatteryDetail>,
    pub power_source: &'static str,
    pub source: &'static str,
    pub coverage: &'static str,
}

/// A battery as reported by the system power driver.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct BatteryDetail {
    pub id: String,
    pub charge_percent: Option<f64>,
    pub health_percent: Option<f64>,
    pub cycle_count: Option<u64>,
    pub state: Option<String>,
    pub full_charge: Option<u64>,
    pub design_capacity: Option<u64>,
    pub capacity_unit: Option<&'static str>,
    pub linux: Option<LinuxBatteryDetails>,
}

#[derive(Default, PartialEq, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct LinuxBatteryDetails {
    pub remaining_energy_wh: Option<f64>,
    pub remaining_charge_mah: Option<f64>,
    pub voltage_v: Option<f64>,
    pub design_voltage_v: Option<f64>,
    pub temperature_c: Option<f64>,
    pub technology: Option<String>,
    pub charge_start_percent: Option<u8>,
    pub charge_end_percent: Option<u8>,
    pub time_to_empty_seconds: Option<u64>,
    pub time_to_full_seconds: Option<u64>,
}

impl BatteryDetail {
    pub(crate) fn from_readings(
        capacity: Option<BatteryReading>,
        charge_percent: Option<f64>,
        cycle_count: Option<u64>,
        state: Option<&str>,
    ) -> Self {
        let health_percent = capacity.as_ref().and_then(|reading| {
            (reading.design != 0)
                .then(|| reading.full_charge as f64 / reading.design as f64 * 100.0)
        });
        Self {
            id: String::new(),
            charge_percent: charge_percent.filter(|value| (0.0..=100.0).contains(value)),
            health_percent,
            cycle_count,
            state: state.map(str::to_owned),
            linux: None,
            full_charge: capacity.as_ref().map(|reading| reading.full_charge),
            design_capacity: capacity.as_ref().map(|reading| reading.design),
            capacity_unit: capacity.map(|reading| match reading.unit {
                BatteryUnit::MicrowattHours => "microwatt_hours",
                BatteryUnit::MicroampHours => "microamp_hours",
                BatteryUnit::MilliwattHours => "milliwatt_hours",
                BatteryUnit::Relative => "relative_units",
            }),
        }
    }

    fn has_reading(&self) -> bool {
        self.charge_percent.is_some()
            || self.health_percent.is_some()
            || self.cycle_count.is_some()
            || self.state.is_some()
            || self.full_charge.is_some()
            || self
                .linux
                .as_ref()
                .is_some_and(|details| *details != LinuxBatteryDetails::default())
    }

    fn is_complete(&self) -> bool {
        self.charge_percent.is_some()
            && self.health_percent.is_some()
            && self.cycle_count.is_some()
            && self.state.is_some()
    }
}

/// Probe battery health, charge, cycle count, and current power source without writing state.
pub fn probe_battery() -> BatterySnapshot {
    let (source, results) = platform::battery_details();
    let power_source = match platform::current_power_state() {
        PowerState::Ac => "ac",
        PowerState::Battery => "battery",
        PowerState::Unknown => "unknown",
    };
    let mut missing = false;
    let mut batteries = Vec::with_capacity(results.len());
    for (index, result) in results.into_iter().enumerate() {
        match result {
            Ok(mut battery) => {
                battery.id = format!("battery-{}", index + 1);
                batteries.push(battery);
            }
            Err(error) if error.quality != Quality::Absent => missing = true,
            Err(_) => {}
        }
    }
    let coverage = if batteries.is_empty() && !missing {
        "absent"
    } else if !batteries.iter().any(BatteryDetail::has_reading) {
        "unavailable"
    } else if missing || !batteries.iter().all(BatteryDetail::is_complete) {
        "partial"
    } else {
        "complete"
    };
    BatterySnapshot {
        batteries,
        power_source,
        source,
        coverage,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charge_and_health_keep_distinct_ranges() {
        let capacity = BatteryReading {
            full_charge: 105,
            design: 100,
            unit: BatteryUnit::Relative,
        };
        let reading = BatteryDetail::from_readings(Some(capacity), Some(0.0), None, None);
        assert_eq!(reading.charge_percent, Some(0.0));
        assert_eq!(reading.health_percent, Some(105.0));
        assert_eq!(reading.capacity_unit, Some("relative_units"));
    }
}
