use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum, error::ErrorKind};
use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use unfalter_core::{CheckData, Observation, Quality};

mod benchmark;
#[cfg(test)]
mod fixtures;
mod history;
mod platform;
#[cfg(feature = "recovery-lab")]
mod recovery;
mod report;
mod scheduler;
mod store;
#[cfg(feature = "experimental-watch")]
mod watch;

#[derive(Parser)]
#[command(version, about = "Inspect system conditions without changing them.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[cfg(feature = "recovery-lab")]
    #[command(flatten)]
    Recovery(recovery::Command),
    /// Read current volume and battery evidence. Writes the result to stdout.
    Check {
        #[arg(long, conflicts_with = "html")]
        json: bool,
        #[arg(long)]
        html: bool,
    },
    /// Watch foreground system memory measurements. Writes to stdout only.
    #[cfg(feature = "experimental-watch")]
    Watch {
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u16).range(1..=600))]
        duration: u16,
        #[arg(long)]
        json: bool,
    },
    /// Save one current collection to local history.
    Collect {
        #[arg(long)]
        tier: Tier,
        #[arg(long)]
        json: bool,
        #[arg(long, hide = true)]
        scheduled: bool,
    },
    /// Run a bounded manual CPU calibration session for the current context.
    Calibrate {
        #[arg(long, default_value = "quick")]
        tier: BenchTier,
        #[arg(long)]
        recalibrate: bool,
        #[arg(long)]
        json: bool,
    },
    /// Run a bounded manual benchmark against a compatible validated reference.
    Benchmark {
        #[arg(long)]
        tier: BenchTier,
        #[arg(long)]
        json: bool,
    },
    /// Inspect local history and baseline status without creating state.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Manage the opt-in current-user light collection job.
    Schedule {
        #[command(subcommand)]
        action: scheduler::Action,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Write a self-contained report from the latest saved collection.
    Report {
        #[arg(long)]
        output: PathBuf,
    },
    /// Export the latest saved collection to stdout.
    Export {
        #[arg(long, required = true)]
        json: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Tier {
    Light,
    Deep,
}

#[derive(Clone, Copy, ValueEnum)]
enum BenchTier {
    Quick,
    Standard,
    Deep,
}

#[derive(Serialize)]
struct Failure {
    code: &'static str,
    message: &'static str,
}

impl Failure {
    const fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }
}

#[derive(Serialize)]
struct Envelope<'a, T> {
    schema_version: u32,
    request_id: &'a str,
    status: &'static str,
    #[serde(flatten)]
    payload: Payload<'a, T>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Payload<'a, T> {
    Data(&'a T),
    Error {
        #[serde(flatten)]
        failure: &'a Failure,
        #[serde(skip_serializing_if = "<[Observation]>::is_empty")]
        observations: &'a [Observation],
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let _ = writeln!(io::stderr(), "could not complete Unfalter output: {error}");
            ExitCode::from(7)
        }
    }
}

fn run() -> io::Result<u8> {
    let now = OffsetDateTime::now_utc();
    let request_id = format!("{:x}-{:x}", now.unix_timestamp_nanos(), std::process::id());
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            error.print()?;
            return Ok(0);
        }
        Err(error) => {
            if std::env::args_os().any(|arg| arg == "--json") {
                let failure = Failure {
                    code: "INVALID_INPUT",
                    message: "Invalid command or options. Run unfalter --help for usage.",
                };
                write_json::<()>(
                    &request_id,
                    "error",
                    Payload::Error {
                        failure: &failure,
                        observations: &[],
                    },
                )?;
            }
            error.print()?;
            return Ok(2);
        }
    };

    match cli.command {
        #[cfg(feature = "recovery-lab")]
        Command::Recovery(command) => recovery::run(command, &request_id),
        Command::Check { json, html } => check(&request_id, now, json, html),
        #[cfg(feature = "experimental-watch")]
        Command::Watch { duration, json } => watch::run(&request_id, duration, json),
        Command::Collect {
            tier,
            json,
            scheduled,
        } => history::collect(&request_id, now, tier, json, scheduled),
        Command::Calibrate {
            tier,
            recalibrate,
            json,
        } => benchmark::calibrate(&request_id, now, tier, recalibrate, json),
        Command::Benchmark { tier, json } => benchmark::benchmark(&request_id, now, tier, json),
        Command::Status { json } => benchmark::status(&request_id, json),
        Command::Schedule { action, json } => scheduler::run(&request_id, now, action, json),
        Command::Report { output } => history::report(&request_id, &output),
        Command::Export { .. } => history::export(&request_id),
    }
}

fn check(request_id: &str, now: OffsetDateTime, json: bool, html: bool) -> io::Result<u8> {
    let sampled_at = now.format(&Rfc3339).map_err(io::Error::other)?;
    let data = CheckData::assess(platform::observe(&sampled_at));
    let status = check_status(&data.observations);
    let (status_name, code, failure) = match status {
        Ok(status) => (status, 0, None),
        Err((code, failure)) => ("error", code, Some(failure)),
    };

    if json {
        let payload = match &failure {
            Some(failure) => Payload::Error {
                failure,
                observations: &data.observations,
            },
            None => Payload::Data(&data),
        };
        write_json(request_id, status_name, payload)?;
    } else {
        let mut output = io::stdout().lock();
        if html {
            report::html(&mut output, &data, &sampled_at, status_name)?;
        } else {
            report::text(&mut output, &data, &sampled_at, status_name)?;
        }
        output.flush()?;
    }
    if let Some(failure) = failure {
        writeln!(io::stderr(), "{}: {}", failure.code, failure.message)?;
    }
    Ok(code)
}

fn write_json<T: Serialize>(
    request_id: &str,
    status: &'static str,
    payload: Payload<'_, T>,
) -> io::Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(
        &mut output,
        &Envelope {
            schema_version: 1,
            request_id,
            status,
            payload,
        },
    )?;
    writeln!(output)?;
    output.flush()
}

fn command_error(
    request_id: &str,
    json: bool,
    (code, failure): (u8, Failure),
    observations: &[Observation],
) -> io::Result<u8> {
    if json {
        write_json::<()>(
            request_id,
            "error",
            Payload::Error {
                failure: &failure,
                observations,
            },
        )?;
    }
    writeln!(io::stderr(), "{}: {}", failure.code, failure.message)?;
    Ok(code)
}

fn check_status(observations: &[Observation]) -> Result<&'static str, (u8, Failure)> {
    if observations
        .iter()
        .all(|item| item.quality == Quality::Valid)
        && !observations.is_empty()
    {
        return Ok("ok");
    }
    if observations
        .iter()
        .any(|item| item.quality == Quality::Valid)
    {
        return Ok("partial");
    }
    let absent =
        |item: &Observation| matches!(item.quality, Quality::Absent | Quality::Unsupported);
    if !observations.is_empty() && observations.iter().all(absent) {
        return Err((
            4,
            Failure {
                code: "UNSUPPORTED",
                message: "Requested measurements are absent or unsupported.",
            },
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
            Failure {
                code: "PERMISSION_DENIED",
                message: "Permission blocked every supported measurement.",
            },
        ));
    }
    Err((
        7,
        Failure {
            code: "NO_USABLE_EVIDENCE",
            message: "No valid measurements were available. Review the probe reasons.",
        },
    ))
}
