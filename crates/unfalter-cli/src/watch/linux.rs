use std::fs::File;
use std::io::{self, ErrorKind, Read};

use unfalter_core::{Probe, ProbeError, Quality};

const MEMORY_PRESSURE: &str = "/proc/pressure/memory";
const MAX_BYTES: u64 = 1024;

pub(super) const METRIC_ID: &str = "linux.memory.psi.some.avg10";
pub(super) const SOURCE: &str = "linux.proc_pressure_memory";
pub(super) const LABEL: &str = "Memory PSI (some, 10 s)";
pub(super) const UNIT: &str = "percent";
pub(super) const INTERVAL_SECONDS: Option<u8> = Some(10);

/// System-wide memory stall pressure (`some avg10`), in percent.
pub(super) fn sample() -> Probe<f64> {
    linux_pressure_avg10(MEMORY_PRESSURE)
}

pub(crate) fn linux_pressure_avg10(path: &str) -> Probe<f64> {
    read_pressure(File::open(path).map_err(read_error)?)
}

fn read_pressure(input: impl Read) -> Probe<f64> {
    let mut contents = String::new();
    input
        .take(MAX_BYTES + 1)
        .read_to_string(&mut contents)
        .map_err(read_error)?;
    if contents.len() as u64 > MAX_BYTES {
        return Err(invalid_pressure());
    }

    let mut pressure = None;
    for line in contents.lines() {
        let mut fields = line.split_ascii_whitespace();
        if fields.next() != Some("some") {
            continue;
        }
        if pressure.is_some() {
            return Err(invalid_pressure());
        }

        let mut averages = fields.filter_map(|field| field.strip_prefix("avg10="));
        let value = averages.next().ok_or_else(invalid_pressure)?;
        let (whole, fraction) = value.split_once('.').ok_or_else(invalid_pressure)?;
        if averages.next().is_some()
            || whole.is_empty()
            || fraction.is_empty()
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|byte| byte.is_ascii_digit())
        {
            return Err(invalid_pressure());
        }
        pressure = Some(
            value
                .parse::<f64>()
                .ok()
                .filter(|value| (0.0..=100.0).contains(value))
                .ok_or_else(invalid_pressure)?,
        );
    }
    pressure.ok_or_else(invalid_pressure)
}

fn read_error(error: io::Error) -> ProbeError {
    match error.kind() {
        ErrorKind::NotFound | ErrorKind::Unsupported => {
            ProbeError::new(Quality::Unsupported, "memory_pressure_source_unavailable")
        }
        ErrorKind::PermissionDenied => {
            ProbeError::new(Quality::Denied, "memory_pressure_read_denied")
        }
        ErrorKind::InvalidData => invalid_pressure(),
        _ => ProbeError::new(Quality::Unavailable, "memory_pressure_read_failed"),
    }
}

fn invalid_pressure() -> ProbeError {
    ProbeError::new(Quality::Invalid, "invalid_memory_pressure_data")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_some_avg10_as_a_percentage() {
        for (value, expected) in [("0.00", 0.0), ("17.56", 17.56), ("100.00", 100.0)] {
            let fixture = format!(
                "some avg10={value} avg60=4.28 avg300=7.92 total=631010\n\
                 full avg10=2.12 avg60=3.38 avg300=5.98 total=476550\n"
            );
            assert_eq!(read_pressure(fixture.as_bytes()).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_missing_duplicate_or_invalid_values() {
        for fixture in [
            "",
            "full avg10=0.00",
            "some avg60=0.00",
            "some avg10=",
            "some avg10=0.00 avg10=1.00",
            "some avg10=0.00\nsome avg10=1.00",
            "some avg10=NaN",
            "some avg10=inf",
            "some avg10=0.1e1",
            "some avg10=-0.01",
            "some avg10=100.01",
        ] {
            assert_eq!(
                read_pressure(fixture.as_bytes()).unwrap_err().quality,
                Quality::Invalid,
                "{fixture:?}"
            );
        }
    }

    #[test]
    fn rejects_an_oversized_read_even_with_a_valid_prefix() {
        let fixture = format!("some avg10=0.00\n{}", " ".repeat(MAX_BYTES as usize));
        assert_eq!(
            read_pressure(fixture.as_bytes()).unwrap_err().quality,
            Quality::Invalid
        );
    }

    #[test]
    fn preserves_native_error_quality() {
        for (kind, quality) in [
            (ErrorKind::NotFound, Quality::Unsupported),
            (ErrorKind::Unsupported, Quality::Unsupported),
            (ErrorKind::PermissionDenied, Quality::Denied),
            (ErrorKind::InvalidData, Quality::Invalid),
            (ErrorKind::Other, Quality::Unavailable),
        ] {
            assert_eq!(read_error(kind.into()).quality, quality);
        }
    }
}
