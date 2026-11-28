use std::{io, path::Path};

use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use unfalter_core::{CheckData, Observation, Quality};

use crate::{Failure, platform, report};

/// Availability of evidence in a completed Machine Check.
#[derive(Clone, Copy, Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Partial,
    Error,
}

impl CheckStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Error => "error",
        }
    }
}

/// One native scan and the evidence used to render its report.
#[derive(Serialize)]
#[cfg_attr(feature = "desktop-contracts", derive(ts_rs::TS))]
pub struct MachineCheck {
    pub(crate) sampled_at_utc: String,
    pub(crate) status: CheckStatus,
    pub(crate) data: CheckData,
    pub(crate) failure: Option<Failure>,
    #[serde(skip)]
    pub(crate) exit_code: u8,
}

impl MachineCheck {
    /// Read current system evidence without creating history or changing settings.
    pub fn run() -> io::Result<Self> {
        Self::run_at(OffsetDateTime::now_utc())
    }

    /// UTC timestamp identifying the scan shown by the desktop app.
    pub fn sampled_at_utc(&self) -> &str {
        &self.sampled_at_utc
    }

    pub(crate) fn run_at(now: OffsetDateTime) -> io::Result<Self> {
        let sampled_at_utc = now.format(&Rfc3339).map_err(io::Error::other)?;
        Ok(Self::from_observations(
            platform::observe(&sampled_at_utc),
            sampled_at_utc,
        ))
    }

    pub(super) fn from_observations(
        observations: Vec<Observation>,
        sampled_at_utc: String,
    ) -> Self {
        let (status, exit_code, failure) = match check_status(&observations) {
            Ok(status) => (status, 0, None),
            Err((code, failure)) => (CheckStatus::Error, code, Some(failure)),
        };
        Self {
            sampled_at_utc,
            status,
            data: CheckData::assess(observations),
            failure,
            exit_code,
        }
    }

    /// Write a self-contained HTML report. Fails if the destination already exists.
    pub fn save_html(&self, path: &Path) -> io::Result<()> {
        report::save(path, &self.data, &self.sampled_at_utc, self.status.as_str())
    }
}

pub(super) fn check_status(observations: &[Observation]) -> Result<CheckStatus, (u8, Failure)> {
    if observations
        .iter()
        .all(|item| item.quality == Quality::Valid)
        && !observations.is_empty()
    {
        return Ok(CheckStatus::Ok);
    }
    if observations
        .iter()
        .any(|item| item.quality == Quality::Valid)
    {
        return Ok(CheckStatus::Partial);
    }
    let absent =
        |item: &Observation| matches!(item.quality, Quality::Absent | Quality::Unsupported);
    if !observations.is_empty() && observations.iter().all(absent) {
        return Err((
            4,
            Failure::new(
                "UNSUPPORTED",
                "Requested measurements are absent or unsupported.",
            ),
        ));
    }
    if observations
        .iter()
        .any(|item| item.quality == Quality::Denied)
        && observations
            .iter()
            .all(|item| item.quality == Quality::Denied || absent(item))
    {
        return Err((
            3,
            Failure::new(
                "PERMISSION_DENIED",
                "Permission blocked every supported measurement.",
            ),
        ));
    }
    Err((
        7,
        Failure::new(
            "NO_USABLE_EVIDENCE",
            "No valid measurements were available. Review the probe reasons.",
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_uses_the_displayed_sample_and_preserves_existing_files() -> io::Result<()> {
        let sampled_at = "2026-01-01T00:00:00Z";
        let check = MachineCheck::from_observations(
            vec![Observation::volume(
                Ok(unfalter_core::VolumeReading {
                    available_bytes: 8,
                    capacity_bytes: 100,
                }),
                "fixture",
                sampled_at.into(),
            )],
            sampled_at.into(),
        );
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("check.html");
        check.save_html(&path)?;
        let report = std::fs::read_to_string(&path)?;
        assert!(report.contains(sampled_at));
        assert!(report.contains(check.data.findings[0].summary));
        assert_eq!(
            check.save_html(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read_to_string(path)?, report);
        Ok(())
    }
}
