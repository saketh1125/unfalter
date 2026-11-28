use serde::Deserialize;
use serde_json::{Value, json};
use unfalter_core::{
    BatteryReading, BatteryUnit, CheckData, Observation, Probe, ProbeError, Quality, VolumeReading,
};

use crate::check_status;

#[derive(Deserialize)]
struct Case {
    name: String,
    volume: Input<[u64; 2]>,
    battery: Input<[u64; 2]>,
    expected: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Input<T> {
    Reading(T),
    Absent,
    Denied,
}

impl<T> Input<T> {
    fn into_probe<U>(self, map: impl FnOnce(T) -> U) -> Probe<U> {
        match self {
            Self::Reading(input) => Ok(map(input)),
            Self::Absent => Err(ProbeError::new(Quality::Absent, "fixture_absent")),
            Self::Denied => Err(ProbeError::new(Quality::Denied, "fixture_denied")),
        }
    }
}

#[test]
fn synthetic_machine_check_matches_expected_contract() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../tests/fixtures/machine-check.json")).unwrap();
    for case in cases {
        let timestamp = "2026-11-28T00:00:00Z";
        let data = CheckData::assess(vec![
            Observation::volume(
                case.volume
                    .into_probe(|[available_bytes, capacity_bytes]| VolumeReading {
                        available_bytes,
                        capacity_bytes,
                    }),
                "fixture.volume",
                timestamp.into(),
            ),
            Observation::battery(
                1,
                case.battery
                    .into_probe(|[full_charge, design]| BatteryReading {
                        full_charge,
                        design,
                        unit: BatteryUnit::MilliwattHours,
                    }),
                "fixture.battery",
                timestamp.into(),
            ),
        ]);
        let status = check_status(&data.observations);
        let (status, exit, error) = match status {
            Ok(status) => (status.as_str(), 0, None),
            Err((code, error)) => ("error", code, Some(error.code)),
        };
        let normalized = serde_json::to_value(&data).unwrap();
        let observations: Vec<_> = normalized["observations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                if item["quality"] == "VALID" {
                    json!([item["quality"], item["value"]])
                } else {
                    assert!(item.get("value").is_none(), "{}", case.name);
                    assert!(item.get("numerator").is_none(), "{}", case.name);
                    assert!(item.get("denominator").is_none(), "{}", case.name);
                    json!([item["quality"]])
                }
            })
            .collect();
        let findings: Vec<_> = data.findings.iter().map(|item| item.rule_id).collect();
        for finding in &data.findings {
            assert_eq!(finding.class, "SYSTEM_CONDITION");
            assert!(
                data.observations
                    .iter()
                    .any(|item| item.id == finding.evidence_ids[0])
            );
        }
        assert_eq!(
            json!({"status": status, "exit": exit, "error": error,
                "observations": observations, "findings": findings}),
            case.expected,
            "{}",
            case.name
        );
    }
}

#[derive(Deserialize)]
struct BaselineFixtureCase {
    name: String,
    sessions: Vec<BaselineFixtureSession>,
    expected: Value,
}

#[derive(Deserialize)]
struct BaselineFixtureSession {
    id: i64,
    role: unfalter_core::baseline::SessionRole,
    candidate: u32,
    date: String,
    power: unfalter_core::baseline::PowerState,
    profile: String,
    temp_c: Option<f64>,
    load: Option<f64>,
    repeats_ms: Vec<f64>,
}

#[test]
fn synthetic_baseline_maturity_matches_expected_contract() {
    use unfalter_core::baseline::{
        BaselineKey, CacheMode, MetricKind, QUICK_CPU_CONFIG_ID, QUICK_CPU_WORKLOAD_ID,
        QUICK_CPU_WORKLOAD_VERSION, RecordedSession, SessionContext, SessionOutcome,
        TemperatureReading, assess_baseline, compute_session_stats, evaluate_context_eligibility,
    };

    let target_key = BaselineKey {
        hardware_epoch: "x86_64:8:fixture-cpu".into(),
        workload_id: QUICK_CPU_WORKLOAD_ID.into(),
        workload_version: QUICK_CPU_WORKLOAD_VERSION,
        config_id: QUICK_CPU_CONFIG_ID.into(),
        os_family: "windows".into(),
        power_source: unfalter_core::baseline::PowerState::Ac,
        profile: "balanced".into(),
        cache_mode: CacheMode::NotApplicable,
    };

    let cases: Vec<BaselineFixtureCase> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/baseline-maturity.json"
    ))
    .unwrap();

    for case in cases {
        let recorded: Vec<RecordedSession> = case
            .sessions
            .into_iter()
            .map(|item| {
                let key = BaselineKey {
                    power_source: item.power,
                    profile: item.profile,
                    ..target_key.clone()
                };
                let ctx = SessionContext {
                    key,
                    os_version: "Windows 11 build 26200".into(),
                    driver_version: None,
                    temperature: match item.temp_c {
                        Some(c) => TemperatureReading::valid(c, "fixture.thermal"),
                        None => TemperatureReading::missing(
                            Quality::Unsupported,
                            "fixture.thermal",
                            "no_thermal",
                        ),
                    },
                    background_cpu_busy: item.load,
                };
                let stats = compute_session_stats(&item.repeats_ms).ok();
                let reasons = evaluate_context_eligibility(
                    SessionOutcome::Completed,
                    item.repeats_ms.len(),
                    &ctx,
                    None,
                );
                let eligible = reasons.is_empty();
                RecordedSession {
                    session_id: item.id,
                    role: item.role,
                    outcome: SessionOutcome::Completed,
                    abort_reason: None,
                    candidate_version: item.candidate,
                    sampled_at_utc: format!("{}T12:00:00Z", item.date),
                    utc_date: item.date,
                    context: ctx,
                    stats,
                    eligible_context: eligible,
                    counts_toward_baseline: eligible,
                    ineligibility_reasons: reasons,
                }
            })
            .collect();

        let assessment = assess_baseline(&target_key, MetricKind::Latency, &recorded, &[]);
        let actual = json!({
            "maturity": assessment.maturity,
            "active_reference_version": assessment.active_reference.as_ref().map(|r| r.reference_version),
            "candidate_sessions": assessment.active_candidate.as_ref().map(|c| c.sessions_completed),
            "degraded_streak": assessment.degraded_streak,
            "finding_state": assessment.finding.as_ref().map(|f| f.state),
        });
        assert_eq!(actual, case.expected, "{}", case.name);
    }
}
