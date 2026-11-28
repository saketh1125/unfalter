use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use unfalter_core::Quality;
use unfalter_core::baseline::{
    BaselineAssessment, HEAVY_CONTENTION_ABORT_LOAD, PowerState, QUICK_CPU_ROUNDS, QUICK_CPU_SEED,
    RecordedSession, SessionOutcome, SessionRole, THERMAL_SAFETY_LIMIT_C, WorkloadSpec,
    compute_session_stats, run_quick_cpu_repeat,
};

use crate::history::store_failure;
use crate::store::{self, Collector, SchedulerTelemetry};
use crate::{BenchTier, Failure, Payload, command_error, platform, write_json};

const PRE_SAMPLE_WINDOW: Duration = Duration::from_millis(150);

#[derive(Serialize)]
struct CalibrationOutput {
    workload: WorkloadSpec,
    session: RecordedSession,
    baseline: BaselineAssessment,
}

#[derive(Serialize)]
struct StatusOutput {
    history_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_collection_run_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_collection_utc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scheduler_telemetry: Option<SchedulerTelemetry>,
    #[cfg(all(windows, feature = "recovery-lab"))]
    recovery_journal: &'static str,
    workload: WorkloadSpec,
    current_context: unfalter_core::baseline::SessionContext,
    baseline: BaselineAssessment,
}

enum AbortGate {
    Cancelled,
    BatteryTransition,
    ThermalLimit,
    HeavyContention,
    BudgetExceeded,
}

impl AbortGate {
    fn reason(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::BatteryTransition => "battery_transition",
            Self::ThermalLimit => "thermal_limit_exceeded",
            Self::HeavyContention => "heavy_contention",
            Self::BudgetExceeded => "budget_exceeded",
        }
    }

    fn failure(&self) -> (u8, Failure) {
        match self {
            Self::Cancelled => (
                7,
                Failure::new("CANCELLED", "Benchmark execution was cancelled."),
            ),
            Self::BatteryTransition => (
                7,
                Failure::new(
                    "SAFETY_ABORT_BATTERY_TRANSITION",
                    "Power source changed during the benchmark; aborted to keep context consistent.",
                ),
            ),
            Self::ThermalLimit => (
                7,
                Failure::new(
                    "SAFETY_ABORT_THERMAL_LIMIT",
                    "Measured temperature reached the thermal safety limit.",
                ),
            ),
            Self::HeavyContention => (
                7,
                Failure::new(
                    "SAFETY_ABORT_HEAVY_CONTENTION",
                    "Background CPU contention exceeded the safety limit.",
                ),
            ),
            Self::BudgetExceeded => (
                7,
                Failure::new(
                    "BUDGET_EXCEEDED",
                    "The bounded repeat-set execution budget expired.",
                ),
            ),
        }
    }
}

pub(super) fn calibrate(
    request_id: &str,
    now: OffsetDateTime,
    tier: BenchTier,
    recalibrate: bool,
    json: bool,
) -> io::Result<u8> {
    run_session(
        request_id,
        now,
        tier,
        SessionRole::Calibration,
        recalibrate,
        json,
    )
}

pub(super) fn benchmark(
    request_id: &str,
    now: OffsetDateTime,
    tier: BenchTier,
    json: bool,
) -> io::Result<u8> {
    run_session(request_id, now, tier, SessionRole::Evaluation, false, json)
}

pub(super) fn status(request_id: &str, json: bool) -> io::Result<u8> {
    let workload = WorkloadSpec::quick_cpu();
    let current_context = platform::benchmark_context(&workload, None);
    let history = match store::read_history_summary() {
        Ok(summary) => summary,
        Err(error) => return command_error(request_id, json, store_failure(&error), &[]),
    };
    let baseline = match store::read_baseline_assessment(&current_context.key, workload.metric_kind)
    {
        Ok(assessment) => assessment,
        Err(error) => return command_error(request_id, json, store_failure(&error), &[]),
    };
    let scheduler_telemetry = match store::read_scheduler_telemetry() {
        Ok(telemetry) => telemetry,
        Err(error) => return command_error(request_id, json, store_failure(&error), &[]),
    };
    let output = StatusOutput {
        history_available: history.is_some(),
        latest_collection_run_id: history.as_ref().map(|(id, _)| *id),
        latest_collection_utc: history.map(|(_, ts)| ts),
        scheduler_telemetry,
        #[cfg(all(windows, feature = "recovery-lab"))]
        recovery_journal: crate::recovery::journal_status(),
        workload,
        current_context,
        baseline,
    };

    if json {
        let status_label = if output.current_context.temperature.quality == Quality::Valid {
            "ok"
        } else {
            "partial"
        };
        write_json(request_id, status_label, Payload::Data(&output))?;
    } else {
        let mut out = io::stdout().lock();
        writeln!(out, "Unfalter Status")?;
        match (
            output.latest_collection_run_id,
            output.latest_collection_utc.as_deref(),
        ) {
            (Some(id), Some(ts)) => {
                writeln!(out, "Local history: available (latest run {id} at {ts})")?
            }
            _ => writeln!(out, "Local history: none")?,
        }
        writeln!(
            out,
            "Context: {} | {} | power={} | profile={}",
            output.current_context.key.os_family,
            output.current_context.os_version,
            output.current_context.key.power_source.as_str(),
            output.current_context.key.profile
        )?;
        write_baseline_summary(&mut out, &output.baseline)?;
        #[cfg(all(windows, feature = "recovery-lab"))]
        writeln!(out, "Recovery lab journal: {}", output.recovery_journal)?;
        if let Some(telemetry) = &output.scheduler_telemetry {
            writeln!(
                out,
                "Scheduled telemetry: {} launches ({} saved, {} not_due, {} no_session).",
                telemetry.launch_count,
                telemetry.work_saved_count,
                telemetry.skipped_not_due_count,
                telemetry.skipped_no_session_count,
            )?;
        }
        out.flush()?;
    }
    Ok(0)
}

fn run_session(
    request_id: &str,
    now: OffsetDateTime,
    tier: BenchTier,
    role: SessionRole,
    recalibrate: bool,
    json: bool,
) -> io::Result<u8> {
    if !matches!(tier, BenchTier::Quick) {
        return command_error(
            request_id,
            json,
            (
                4,
                Failure::new(
                    "UNSUPPORTED_TIER",
                    "Only the quick CPU benchmark tier is supported in the preview.",
                ),
            ),
            &[],
        );
    }

    let workload = WorkloadSpec::quick_cpu();
    let collector = match Collector::acquire() {
        Ok(collector) => collector,
        Err(error) => return command_error(request_id, json, store_failure(&error), &[]),
    };

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let _cancel_guard = platform::install_cancel_guard(Arc::clone(&cancel_flag));

    let pre_cpu_a = platform::sample_cpu_times();
    thread::sleep(PRE_SAMPLE_WINDOW);
    let pre_cpu_b = platform::sample_cpu_times();
    let initial_load = platform::external_cpu_busy(&pre_cpu_a, &pre_cpu_b);

    let mut context = platform::benchmark_context(&workload, initial_load);
    if role == SessionRole::Calibration
        && let Err(error) =
            collector.check_calibration_ready(&context.key, workload.metric_kind, recalibrate)
    {
        return command_error(request_id, json, store_failure(&error), &[]);
    }

    let sampled_at_utc = now.format(&Rfc3339).map_err(io::Error::other)?;
    let utc_date = sampled_at_utc
        .get(..10)
        .ok_or_else(|| io::Error::other("invalid RFC3339 timestamp"))?
        .to_string();
    let unix_time = now.unix_timestamp();

    if let Some(gate) = check_initial_gates(&cancel_flag, &context, initial_load) {
        let _ = collector.record_benchmark_session(
            role,
            recalibrate,
            SessionOutcome::Aborted,
            Some(gate.reason()),
            &sampled_at_utc,
            unix_time,
            &utc_date,
            &context,
            None,
            workload.metric_kind,
        );
        return command_error(request_id, json, gate.failure(), &[]);
    }

    let initial_power = context.key.power_source;
    let set_deadline = Instant::now() + Duration::from_millis(workload.repeat_set_budget_ms);
    let mut repeats_ms = Vec::with_capacity(workload.repeats_required);
    let mut max_load = initial_load;
    let mut aborted: Option<AbortGate> = None;

    for repeat_idx in 0..workload.repeats_required {
        if platform::is_cancelled(&cancel_flag) {
            aborted = Some(AbortGate::Cancelled);
            break;
        }
        if Instant::now() >= set_deadline {
            aborted = Some(AbortGate::BudgetExceeded);
            break;
        }
        let cpu_before = platform::sample_cpu_times();
        let started = Instant::now();
        let seed = QUICK_CPU_SEED ^ ((repeat_idx as u64).wrapping_add(1));
        let run_result = run_quick_cpu_repeat(seed, QUICK_CPU_ROUNDS, || {
            platform::is_cancelled(&cancel_flag) || Instant::now() >= set_deadline
        });
        let elapsed = started.elapsed();
        let cpu_after = platform::sample_cpu_times();

        if run_result.is_none() {
            aborted = Some(if platform::is_cancelled(&cancel_flag) {
                AbortGate::Cancelled
            } else {
                AbortGate::BudgetExceeded
            });
            break;
        }

        let elapsed_ms = (elapsed.as_nanos().max(1) as f64) / 1_000_000.0;
        repeats_ms.push(elapsed_ms);

        let now_power = platform::current_power_state();
        if initial_power != PowerState::Unknown
            && now_power != PowerState::Unknown
            && now_power != initial_power
        {
            aborted = Some(AbortGate::BatteryTransition);
            break;
        }
        let now_temp = platform::current_temperature();
        if now_temp.quality == Quality::Valid
            && let Some(temp_c) = now_temp.value_c
            && temp_c >= THERMAL_SAFETY_LIMIT_C
        {
            aborted = Some(AbortGate::ThermalLimit);
            break;
        }
        if let Some(repeat_load) = platform::external_cpu_busy(&cpu_before, &cpu_after) {
            max_load = Some(max_load.map_or(repeat_load, |prev| prev.max(repeat_load)));
            if repeat_load > HEAVY_CONTENTION_ABORT_LOAD {
                aborted = Some(AbortGate::HeavyContention);
                break;
            }
        }
    }

    context.background_cpu_busy = max_load;

    if let Some(gate) = aborted {
        let _ = collector.record_benchmark_session(
            role,
            recalibrate,
            SessionOutcome::Aborted,
            Some(gate.reason()),
            &sampled_at_utc,
            unix_time,
            &utc_date,
            &context,
            None,
            workload.metric_kind,
        );
        return command_error(request_id, json, gate.failure(), &[]);
    }

    let stats = match compute_session_stats(&repeats_ms) {
        Ok(stats) => stats,
        Err(msg) => {
            return command_error(
                request_id,
                json,
                (7, Failure::new("INVALID_WORKLOAD_RESULT", msg)),
                &[],
            );
        }
    };

    let (session, baseline) = match collector.record_benchmark_session(
        role,
        recalibrate,
        SessionOutcome::Completed,
        None,
        &sampled_at_utc,
        unix_time,
        &utc_date,
        &context,
        Some(&stats),
        workload.metric_kind,
    ) {
        Ok(saved) => saved,
        Err(error) => return command_error(request_id, json, store_failure(&error), &[]),
    };
    drop(collector);

    let status_label =
        if session.eligible_context && session.context.temperature.quality == Quality::Valid {
            "ok"
        } else {
            "partial"
        };

    let payload = CalibrationOutput {
        workload,
        session,
        baseline,
    };

    if json {
        write_json(request_id, status_label, Payload::Data(&payload))?;
    } else {
        write_text_output(&payload)?;
    }
    Ok(0)
}

fn check_initial_gates(
    cancel_flag: &AtomicBool,
    context: &unfalter_core::baseline::SessionContext,
    initial_load: Option<f64>,
) -> Option<AbortGate> {
    if platform::is_cancelled(cancel_flag) {
        return Some(AbortGate::Cancelled);
    }
    if context.temperature.quality == Quality::Valid
        && let Some(temp_c) = context.temperature.value_c
        && temp_c >= THERMAL_SAFETY_LIMIT_C
    {
        return Some(AbortGate::ThermalLimit);
    }
    if initial_load.is_some_and(|load| load > HEAVY_CONTENTION_ABORT_LOAD) {
        return Some(AbortGate::HeavyContention);
    }
    None
}

fn write_text_output(payload: &CalibrationOutput) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let role_name = match payload.session.role {
        SessionRole::Calibration => "Calibration",
        SessionRole::Evaluation => "Benchmark",
    };
    writeln!(
        out,
        "Unfalter Quick CPU {role_name} | {} | session {}",
        payload.session.sampled_at_utc, payload.session.session_id
    )?;
    if let Some(stats) = &payload.session.stats {
        writeln!(
            out,
            "Workload {} v{} ({}): median {:.2} ms, scaled MAD {:.2} ms ({:.1}% variability), repeats {:?}",
            payload.workload.id,
            payload.workload.version,
            payload.workload.config_id,
            stats.median_ms,
            stats.scaled_mad_ms,
            stats.variability_ratio * 100.0,
            stats
                .repeats_ms
                .iter()
                .map(|ms| format!("{ms:.2}"))
                .collect::<Vec<_>>()
        )?;
    }
    let temp_desc = match payload.session.context.temperature.value_c {
        Some(c) => format!("{c:.1} C ({})", payload.session.context.temperature.source),
        None => format!(
            "{} ({})",
            payload.session.context.temperature.quality.label(),
            payload
                .session
                .context
                .temperature
                .reason
                .as_deref()
                .unwrap_or("unavailable")
        ),
    };
    let load_desc = match payload.session.context.background_cpu_busy {
        Some(load) => format!("{:.1}%", load * 100.0),
        None => "unavailable".into(),
    };
    writeln!(
        out,
        "Context: power={}, profile={}, temp={}, background_cpu_busy={}",
        payload.session.context.key.power_source.as_str(),
        payload.session.context.key.profile,
        temp_desc,
        load_desc
    )?;
    if !payload.session.counts_toward_baseline {
        writeln!(
            out,
            "Session did not advance baseline ({:?}).",
            payload.session.ineligibility_reasons
        )?;
    }
    write_baseline_summary(&mut out, &payload.baseline)?;
    out.flush()
}

fn write_baseline_summary(out: &mut impl Write, baseline: &BaselineAssessment) -> io::Result<()> {
    writeln!(out, "Baseline maturity: {:?}", baseline.maturity)?;
    if let Some(reference) = &baseline.active_reference {
        writeln!(
            out,
            "Active reference v{}: median {:.2} ms, scaled MAD {:.2} ms, threshold {:.1}%, thermal coverage {:?}",
            reference.reference_version,
            reference.median_ms,
            reference.scaled_mad_ms,
            reference.threshold_fraction * 100.0,
            reference.thermal_coverage
        )?;
    }
    if let Some(candidate) = &baseline.active_candidate {
        writeln!(
            out,
            "Calibration candidate v{}: {}/{} eligible UTC dates ({:?})",
            candidate.candidate_version,
            candidate.sessions_completed,
            candidate.sessions_required,
            candidate.supporting_dates
        )?;
    }
    if let Some(finding) = &baseline.finding {
        writeln!(
            out,
            "{} [{} | {:?} confidence] — {}",
            finding.rule_id,
            finding.state.as_str(),
            finding.confidence,
            finding.summary
        )?;
    }
    Ok(())
}
