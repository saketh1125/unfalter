use std::io::{self, BufWriter, Write};
use std::path::Path;

use unfalter_core::{BATTERY_METRIC, CheckData, Observation, VOLUME_METRIC};

const STYLE: &str = "
:root { color-scheme: light dark; font-family: system-ui, sans-serif; }
body { max-width: 52rem; margin: 3rem auto; padding: 0 1rem; line-height: 1.55; }
h1, h2, h3 { line-height: 1.2; }
a { color: LinkText; }
article { border: 1px solid GrayText; border-radius: .4rem; padding: 1rem; margin: 1rem 0; }
article h3 { margin: 0; }
article p:last-child { margin-bottom: 0; }
code { overflow-wrap: anywhere; }
";

pub(super) fn save(
    path: &Path,
    data: &CheckData,
    sampled_at: &str,
    status: &str,
) -> io::Result<()> {
    save_report(path, |output| html(output, data, sampled_at, status))
}

pub(super) fn save_report(
    path: &Path,
    render: impl FnOnce(&mut BufWriter<&mut std::fs::File>) -> io::Result<()>,
) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let mut temporary = tempfile::NamedTempFile::new_in(parent.unwrap_or_else(|| Path::new(".")))?;
    {
        let mut output = BufWriter::new(temporary.as_file_mut());
        render(&mut output)?;
        output.flush()?;
    }
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    Ok(())
}

pub(super) fn html(
    output: &mut impl Write,
    data: &CheckData,
    sampled_at: &str,
    status: &str,
) -> io::Result<()> {
    html_start(output, data, sampled_at, status, "Unfalter Machine Check")?;
    writeln!(output, "</main></body></html>")
}

pub(super) fn html_start(
    output: &mut impl Write,
    data: &CheckData,
    sampled_at: &str,
    status: &str,
    title: &'static str,
) -> io::Result<()> {
    let sampled_at = escape_html(sampled_at);
    writeln!(output, "<!doctype html>")?;
    writeln!(output, "<html lang=\"en\"><head><meta charset=\"utf-8\">")?;
    writeln!(
        output,
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">"
    )?;
    writeln!(
        output,
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\">"
    )?;
    writeln!(
        output,
        "<title>{title}</title><style>{STYLE}</style></head><body><main>"
    )?;
    writeln!(
        output,
        "<h1>{title}</h1><p><time datetime=\"{sampled_at}\">{sampled_at}</time> · {}</p>",
        escape_html(coverage_label(status))
    )?;
    writeln!(output, "<h2>Findings</h2>")?;
    if data.findings.is_empty() {
        writeln!(output, "<p>{}</p>", empty_findings(status))?;
    }
    for finding in &data.findings {
        let evidence_id = escape_html(&finding.evidence_ids[0]);
        writeln!(
            output,
            "<article><h3>{}</h3><p>{}</p><p>{}</p><p><code>{}</code> · {} confidence · <a href=\"#{evidence_id}\">View evidence</a></p></article>",
            escape_html(finding.summary),
            escape_html(finding.next_step),
            escape_html(finding.alternatives),
            escape_html(finding.rule_id),
            escape_html(finding.confidence)
        )?;
    }
    writeln!(output, "<h2>Evidence and coverage</h2>")?;
    for observation in &data.observations {
        let id = escape_html(&observation.id);
        let metric = escape_html(metric_label(observation));
        let source = escape_html(&observation.source);
        let quality = observation.quality.label();
        let details = escape_html(&evidence_value(observation));
        writeln!(
            output,
            "<article id=\"{id}\"><h3>{metric}</h3><p>{details}</p><p>{quality} · <code>{source}</code></p></article>"
        )?;
    }
    Ok(())
}

pub(super) fn text(
    output: &mut impl Write,
    data: &CheckData,
    sampled_at: &str,
    status: &str,
) -> io::Result<()> {
    writeln!(
        output,
        "Unfalter Machine Check | {sampled_at} | {}",
        coverage_label(status)
    )?;
    if data.findings.is_empty() {
        writeln!(output, "{}", empty_findings(status))?;
    }
    for observation in &data.observations {
        writeln!(
            output,
            "{} — {} ({}, {})",
            metric_label(observation),
            evidence_value(observation),
            observation.quality.label(),
            observation.source
        )?;
    }
    for finding in &data.findings {
        writeln!(
            output,
            "{} — {} {}",
            finding.rule_id, finding.summary, finding.next_step
        )?;
    }
    Ok(())
}

fn coverage_label(status: &str) -> &'static str {
    match status {
        "ok" => "Measurements available",
        "partial" => "Partial coverage",
        _ => "Measurements unavailable",
    }
}

fn empty_findings(status: &str) -> &'static str {
    if status == "error" {
        "There was no usable evidence to assess. See coverage below."
    } else {
        "No supported condition was flagged by the available measurements."
    }
}

fn metric_label(observation: &Observation) -> &'static str {
    match observation.metric_id.as_ref() {
        VOLUME_METRIC => "System volume available space",
        BATTERY_METRIC => "Battery full-charge capacity",
        _ => "System measurement",
    }
}

fn evidence_value(observation: &Observation) -> String {
    match (
        observation.value,
        observation.numerator,
        observation.denominator,
        observation.input_unit.as_deref(),
    ) {
        (Some(value), Some(numerator), Some(denominator), Some(unit)) => {
            format!(
                "{:.1}% ({numerator} / {denominator} {})",
                value * 100.0,
                unit.replace('_', " ")
            )
        }
        _ => observation
            .reason
            .as_deref()
            .unwrap_or("no_measurement")
            .replace('_', " "),
    }
}

pub(super) fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use unfalter_core::VolumeReading;

    #[test]
    fn report_escapes_evidence_and_uses_only_local_links() {
        let data = CheckData::assess(vec![Observation::volume(
            Ok(VolumeReading {
                available_bytes: 5,
                capacity_bytes: 100,
            }),
            "probe<&>\"'",
            "2026-11-28T00:00:00Z".into(),
        )]);
        let mut bytes = Vec::new();
        html(&mut bytes, &data, "2026-11-28T00:00:00Z", "ok").unwrap();
        let page = String::from_utf8(bytes).unwrap();
        assert!(page.contains("probe&lt;&amp;&gt;&quot;&#39;"));
        assert!(page.contains("href=\"#system-volume:volume.available_ratio\""));
        assert!(page.contains("id=\"system-volume:volume.available_ratio\""));
        for forbidden in ["https:", "http:", "<script", " src=", "<link"] {
            assert!(!page.contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn checked_in_sample_report_matches_renderer_and_is_self_contained() {
        use unfalter_core::{BatteryReading, BatteryUnit};

        let timestamp = "2026-11-28T00:00:00Z";
        let data = CheckData::assess(vec![
            Observation::volume(
                Ok(VolumeReading {
                    available_bytes: 5_368_709_120,
                    capacity_bytes: 107_374_182_400,
                }),
                "fixture.volume",
                timestamp.into(),
            ),
            Observation::battery(
                1,
                Ok(BatteryReading {
                    full_charge: 35_000,
                    design: 50_000,
                    unit: BatteryUnit::MilliwattHours,
                }),
                "fixture.battery",
                timestamp.into(),
            ),
        ]);
        let mut bytes = Vec::new();
        html(&mut bytes, &data, timestamp, "ok").unwrap();
        let rendered = String::from_utf8(bytes).unwrap();
        let checked_in = include_str!("../../../docs/sample-report.html").replace("\r\n", "\n");
        assert_eq!(checked_in, rendered);
        for forbidden in ["https:", "http:", "<script", " src=", "<link"] {
            assert!(!checked_in.contains(forbidden), "{forbidden}");
        }
    }
}
