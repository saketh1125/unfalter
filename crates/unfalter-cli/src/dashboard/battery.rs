use serde::Serialize;
use unfalter_core::baseline::PowerState;
use unfalter_core::{BatteryReading, BatteryUnit, Quality};

use crate::platform;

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
