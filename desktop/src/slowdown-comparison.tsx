import type { SlowdownCapture } from './contracts';
import { formatBytes } from './display';

type Metric = SlowdownCapture['summary']['metrics'][number];

const metrics = [
  { key: 'cpu_percent', label: 'CPU', unit: '%', changeUnit: ' pp' },
  { key: 'available_memory_bytes', label: 'Available RAM', unit: '', changeUnit: '' },
  { key: 'commit_percent', label: 'Memory commit', unit: '%', changeUnit: ' pp' },
  { key: 'pages_input_per_sec', label: 'Pages read from disk', unit: ' pages/s', changeUnit: ' pages/s' },
  { key: 'memory_pressure_percent', label: 'Memory stall time', unit: '%', changeUnit: ' pp' },
  { key: 'io_pressure_percent', label: 'I/O stall time', unit: '%', changeUnit: ' pp' },
  { key: 'swap_pages_in_per_sec', label: 'Pages read from swap', unit: ' pages/s', changeUnit: ' pages/s' },
  { key: 'disk_read_latency_ms', label: 'Disk read latency', unit: ' ms', changeUnit: ' ms' },
  { key: 'disk_write_latency_ms', label: 'Disk write latency', unit: ' ms', changeUnit: ' ms' },
] as const satisfies readonly { key: Metric['metric']; label: string; unit: string; changeUnit: string }[];

const powerLabels: Record<SlowdownCapture['power_source'], string> = {
  ac: 'Plugged in',
  battery: 'On battery',
  changed: 'Power source changed',
  unknown: 'Power source unavailable',
};
const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
const signedNumber = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2, signDisplay: 'exceptZero' });
const timestamp = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'medium' });

function CaptureContext({ label, capture }: { label: string; capture: SlowdownCapture }) {
  const date = new Date(capture.recorded_at_utc);
  return (
    <div>
      <strong>{label}</strong>
      <p>{Number.isNaN(date.getTime()) ? 'Recording time unavailable' : <time dateTime={capture.recorded_at_utc}>{timestamp.format(date)}</time>}</p>
      <p>{powerLabels[capture.power_source]} · {number.format(capture.elapsed_ms / 1000)} s</p>
    </div>
  );
}

function Median({ metric, value, total }: { metric: typeof metrics[number]; value?: Metric; total: number }) {
  const median = value?.median;
  let formatted = 'Unavailable';
  if (median != null) {
    formatted = metric.key === 'available_memory_bytes' ? formatBytes(median) : `${number.format(median)}${metric.unit}`;
  }
  return (
    <td>
      {formatted}
      <br /><small className="quiet">{value?.sample_count ?? 0} of {total} samples</small>
    </td>
  );
}

function formatChange(metric: typeof metrics[number], difference: number) {
  if (metric.key === 'available_memory_bytes') {
    const sign = difference < 0 ? '−' : difference > 0 ? '+' : '';
    return `${sign}${formatBytes(Math.abs(difference))}`;
  }
  return `${signedNumber.format(difference)}${metric.changeUnit}`;
}

function ObservedProcesses({ label, capture }: { label: string; capture: SlowdownCapture }) {
  const { processes, process_sample_count: observed } = capture.summary;
  return (
    <div className="action-note slowdown-processes">
      <h3>{label} · peak observed CPU</h3>
      <p>{observed} of {capture.sample_count} intervals had per-process CPU data</p>
      {processes.length > 0 ? (
        <ul className="process-list">{processes.map((process) => (
          <li className="startup-row" key={process.name}>
            <span>{process.name}</span><strong>{number.format(process.peak_cpu_percent)}%</strong>
          </li>
        ))}</ul>
      ) : <p>No top processes recorded.</p>}
    </div>
  );
}

export function SlowdownComparison({ before, after, linux }: { before: SlowdownCapture; after: SlowdownCapture; linux: boolean }) {
  const powerChanged = before.power_source === 'changed' || after.power_source === 'changed';
  const powerUnknown = before.power_source === 'unknown' || after.power_source === 'unknown';
  const powerMismatch = !powerChanged && !powerUnknown && before.power_source !== after.power_source;
  const durationMismatch = Math.abs(before.elapsed_ms - after.elapsed_ms) > 5_000;
  const showChanges = !powerChanged && !powerUnknown && !powerMismatch && !durationMismatch;
  const visibleMetrics = metrics.filter(({ key }) => {
    switch (key) {
      case 'memory_pressure_percent':
      case 'io_pressure_percent':
      case 'swap_pages_in_per_sec': return linux;
      case 'commit_percent':
      case 'pages_input_per_sec': return !linux;
      default: return true;
    }
  });

  return (
    <section className="slowdown-comparison" aria-labelledby="slowdown-comparison-title">
      <header className="panel-header">
        <h3 id="slowdown-comparison-title">Before and after</h3>
        <p>Medians use the available readings from each recording.</p>
      </header>
      <div className="action-note slowdown-comparison-context">
        <CaptureContext label="Before" capture={before} />
        <CaptureContext label="After" capture={after} />
      </div>
      {!showChanges && (
        <div className="action-note">
          <p>Changes unavailable for these recordings.</p>
          {powerChanged && <p>The power source changed during a recording.</p>}
          {powerUnknown && <p>Power source information is unavailable for a recording.</p>}
          {powerMismatch && <p>The recordings used different power sources.</p>}
          {durationMismatch && <p>The recording lengths differ by more than 5 seconds.</p>}
        </div>
      )}
      <div className="slowdown-comparison-table-wrap" role="region" aria-label="Comparison table" tabIndex={0}>
        <table className="slowdown-comparison-table" aria-label="Median measurements and available sample counts">
          <thead><tr><th scope="col">Metric</th><th scope="col">Before</th><th scope="col">After</th><th scope="col" aria-label="Change, after minus before">Change</th></tr></thead>
          <tbody>{visibleMetrics.map((metric) => {
            const beforeValue = before.summary.metrics.find(({ metric: key }) => key === metric.key);
            const afterValue = after.summary.metrics.find(({ metric: key }) => key === metric.key);
            const beforeMedian = beforeValue?.median;
            const afterMedian = afterValue?.median;
            const enoughReadings = (beforeValue?.sample_count ?? 0) >= 2 && (afterValue?.sample_count ?? 0) >= 2;
            const change = showChanges && enoughReadings && beforeMedian != null && afterMedian != null
              ? formatChange(metric, afterMedian - beforeMedian)
              : 'Unavailable';
            return (
              <tr key={metric.key}>
                <th scope="row">{metric.label}</th>
                <Median metric={metric} value={beforeValue} total={before.sample_count} />
                <Median metric={metric} value={afterValue} total={after.sample_count} />
                <td>{change}</td>
              </tr>
            );
          })}</tbody>
        </table>
      </div>
      <p className="action-note">Changes use unrounded medians and require at least two readings per recording. Process peaks come from the top CPU processes observed in sampled intervals.</p>
      <div className="slowdown-comparison-processes">
        <ObservedProcesses label="Before" capture={before} />
        <ObservedProcesses label="After" capture={after} />
      </div>
    </section>
  );
}
