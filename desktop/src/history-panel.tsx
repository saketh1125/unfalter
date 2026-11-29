import { invoke } from '@tauri-apps/api/core';
import { useEffect, useState } from 'react';
import type { SnapshotComparison, SnapshotHistory, SnapshotMetric, SnapshotReading } from './contracts';
import { formatPercent, friendly } from './display';

const dateTime = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'medium' });
const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
const signed = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2, signDisplay: 'exceptZero' });

function formatTime(value: string) {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? 'Time unavailable' : dateTime.format(date);
}

function displayReading(reading: SnapshotReading | null) {
  if (!reading) return 'Unrecorded';
  return reading.ratio == null ? friendly(reading.quality.toLowerCase()) : formatPercent(reading.ratio * 100);
}

function metricLabel(metric: SnapshotMetric) {
  if (metric.metric === 'storage_available') return 'System volume free space';
  return `${friendly(metric.entity_id.replaceAll('-', '_'))} reported full-charge capacity`;
}

function Comparison({ result }: { result: SnapshotComparison }) {
  if (!result.metrics.length) return <p className="action-note">The selected scans contain no battery or storage readings.</p>;
  return (
    <div className="slowdown-comparison-table-wrap" tabIndex={0} role="region" aria-label="Snapshot comparison">
      <table className="slowdown-comparison-table">
        <thead><tr>
          <th scope="col">Reading</th>
          <th scope="col">Earlier<br /><time dateTime={result.earlier_sampled_at_utc}>{formatTime(result.earlier_sampled_at_utc)}</time></th>
          <th scope="col">Current<br /><time dateTime={result.current_sampled_at_utc}>{formatTime(result.current_sampled_at_utc)}</time></th>
          <th scope="col">Change</th>
        </tr></thead>
        <tbody>{result.metrics.map((metric) => (
          <tr key={`${metric.metric}/${metric.entity_id}`}>
            <th scope="row">{metricLabel(metric)}</th>
            <td>{displayReading(metric.earlier)}</td>
            <td>{displayReading(metric.current)}</td>
            <td>{metric.change_ratio == null ? metric.comparison_note : `${signed.format(metric.change_ratio * 100)} pp`}</td>
          </tr>
        ))}</tbody>
      </table>
    </div>
  );
}

export function HistoryPanel({ sampledAtUtc, refreshing }: { sampledAtUtc?: string; refreshing: boolean }) {
  const [history, setHistory] = useState<SnapshotHistory>();
  const [loadedFor, setLoadedFor] = useState<string | undefined>(undefined);
  const [historyError, setHistoryError] = useState('');
  const [reload, setReload] = useState(0);
  const [reading, setReading] = useState(true);
  const [operation, setOperation] = useState<'save' | 'compare'>();
  const [selected, setSelected] = useState('');
  const [comparison, setComparison] = useState<SnapshotComparison>();
  const [savedAt, setSavedAt] = useState('');
  const [error, setError] = useState('');

  useEffect(() => {
    let canceled = false;
    setReading(true);
    setHistoryError('');
    void invoke<SnapshotHistory>('read_snapshot_history', { sampledAtUtc: sampledAtUtc ?? null })
      .then((result) => {
        if (canceled) return;
        setHistory(result);
        setLoadedFor(sampledAtUtc);
      })
      .catch((failure: unknown) => {
        if (canceled) return;
        setHistory(undefined);
        setHistoryError(typeof failure === 'string' ? failure : 'Local history could not be read.');
      })
      .finally(() => { if (!canceled) setReading(false); });
    return () => { canceled = true; };
  }, [sampledAtUtc, reload]);

  const runs = history?.snapshots ?? [];
  const currentSaved = !!sampledAtUtc && (savedAt === sampledAtUtc || runs.some((run) => run.sampled_at_utc === sampledAtUtc));
  const canCompare = loadedFor === sampledAtUtc && runs.some((run) => run.run_id === selected && run.can_compare);
  const pending = refreshing || !!operation;
  const reference = history?.cpu_reference;

  async function save() {
    if (!sampledAtUtc) return;
    setOperation('save');
    setError('');
    try {
      await invoke('save_snapshot', { sampledAtUtc });
      setSavedAt(sampledAtUtc);
      setReload((value) => value + 1);
    } catch (failure) {
      setError(typeof failure === 'string' ? failure : 'The snapshot could not be saved.');
    } finally {
      setOperation(undefined);
    }
  }

  async function compare() {
    if (!sampledAtUtc || !canCompare) return;
    setOperation('compare');
    setComparison(undefined);
    setError('');
    try {
      setComparison(await invoke<SnapshotComparison>('compare_snapshot', { sampledAtUtc, earlierRunId: selected }));
    } catch (failure) {
      setError(typeof failure === 'string' ? failure : 'The comparison could not finish.');
    } finally {
      setOperation(undefined);
    }
  }

  return (
    <>
      <section className="panel">
        <header className="action-header">
          <div><h2>Saved snapshots</h2><p>Save the current Machine Check to local history.</p></div>
          <button className="button" disabled={pending || !sampledAtUtc || currentSaved} onClick={() => void save()}>
            {operation === 'save' ? 'Saving…' : 'Save snapshot'}
          </button>
        </header>
        {currentSaved && <p className="action-note" role="status">Current scan saved to local history.</p>}
        {historyError && <p className="action-note" role="alert">{historyError}</p>}
        {error && <p className="action-note" role="alert">{error}</p>}
        {reading ? <p className="action-note" role="status">Reading history…</p> : history && (
          <>
            <label className="device-picker">Earlier snapshot
              <select disabled={pending || !runs.some((run) => run.can_compare)} value={canCompare ? selected : ''} onChange={(event) => {
                setSelected(event.target.value);
                setComparison(undefined);
                setError('');
              }}>
                <option value="">Choose a saved scan</option>
                {runs.map((run) => <option key={run.run_id} value={run.run_id} disabled={!run.can_compare}>
                  {formatTime(run.sampled_at_utc)} · #{run.run_id}{run.sampled_at_utc === sampledAtUtc ? ' · Current scan' : ''}
                </option>)}
              </select>
            </label>
            <div className="action-footer">
              <p>{runs.some((run) => run.can_compare) ? 'Compare storage and battery readings from the two scans.' : 'A saved scan taken before the current scan is required.'}</p>
              <button className="button" disabled={pending || !canCompare} onClick={() => void compare()}>
                {operation === 'compare' ? 'Comparing…' : 'Compare with an earlier snapshot'}
              </button>
            </div>
            {comparison?.current_sampled_at_utc === sampledAtUtc && comparison && <Comparison result={comparison} />}
          </>
        )}
        <p className="action-note">Successful collection writes prune snapshots older than 48 hours.</p>
      </section>
      <section className="panel">
        <header className="panel-header"><h2>CPU reference</h2><p>CLI Quick CPU baseline for the current hardware and power context.</p></header>
        {reference ? <dl className="details">
          <div><dt>Validated reference</dt><dd>Version {reference.reference_version} · <time dateTime={reference.validated_at_utc}>{formatTime(reference.validated_at_utc)}</time></dd></div>
          <div><dt>Median benchmark time</dt><dd>{number.format(reference.median_ms)} ms</dd></div>
          <div><dt>Benchmark slowdown threshold</dt><dd>{formatPercent(reference.threshold_percent)}</dd></div>
          <div><dt>Thermal coverage</dt><dd>{friendly(reference.thermal_coverage)}</dd></div>
        </dl> : <p className="action-note">{reading ? 'Reading reference status…' : history ? 'No validated CPU reference for the current hardware and power context.' : 'CPU reference status is unavailable.'}</p>}
      </section>
    </>
  );
}
