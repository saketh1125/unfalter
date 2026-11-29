import { Channel, invoke } from '@tauri-apps/api/core';
import { useLayoutEffect, useRef, useState, type Dispatch, type SetStateAction } from 'react';
import type { SlowdownCapture } from './contracts';
import { formatBytes } from './display';
import { SlowdownComparison } from './slowdown-comparison';

type CaptureResult =
  | { status: 'completed'; capture: SlowdownCapture }
  | { status: 'canceled' }
  | { status: 'failed'; message: string };

type Request = { id?: number; leaving: boolean; discard: boolean };
type CaptureSlot = 'before' | 'after';
export type SlowdownRecordings = Partial<Record<CaptureSlot, SlowdownCapture>>;

export type SlowdownRecordingState = {
  recordings: SlowdownRecordings;
  setRecordings: Dispatch<SetStateAction<SlowdownRecordings>>;
};

const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });

function metric(value: number | null | undefined, unit: string) {
  return value == null ? 'Unavailable' : `${number.format(value)}${unit}`;
}

export function SlowdownPanel({ platform, onStarted, recordings, setRecordings }: SlowdownRecordingState & { platform?: string; onStarted: () => void }) {
  const request = useRef<Request | null>(null);
  const [pending, setPending] = useState(false);
  const [recordingId, setRecordingId] = useState<number>();
  const [canceling, setCanceling] = useState(false);
  const [showing, setShowing] = useState<CaptureSlot>(recordings.after ? 'after' : 'before');
  const [selected, setSelected] = useState<number>();
  const [status, setStatus] = useState('');
  const [error, setError] = useState('');
  const linux = platform === 'linux';
  const supported = platform === 'windows' || linux;
  const { before, after } = recordings;
  const capture = recordings[showing];
  const next = before ? 'after' : 'before';

  useLayoutEffect(() => () => {
    const active = request.current;
    if (!active) return;
    active.leaving = true;
    if (active.id !== undefined) void invoke('cancel_slowdown', { id: active.id }).catch(() => {});
  }, []);

  async function start(slot: CaptureSlot) {
    if (request.current) return;
    const active: Request = { leaving: false, discard: false };
    request.current = active;
    setPending(true);
    setError('');
    setStatus(`Recording ${slot}. Reproduce the slowdown now.`);
    const result = new Channel<CaptureResult>();
    result.onmessage = (message) => {
      if (request.current !== active) return;
      request.current = null;
      if (active.leaving) return;
      setPending(false);
      setCanceling(false);
      setRecordingId(undefined);
      if (active.discard || message.status === 'canceled') {
        setStatus('Recording canceled.');
      } else if (message.status === 'completed') {
        setRecordings((current) => slot === 'before' ? { before: message.capture } : { ...current, after: message.capture });
        setShowing(slot);
        setSelected(undefined);
        setStatus(slot === 'before' ? 'Before recorded.' : 'After recorded.');
      } else {
        setStatus('');
        setError(message.message);
      }
    };
    try {
      onStarted();
      active.id = await invoke<number>('start_slowdown', { result });
      if (active.leaving) void invoke('cancel_slowdown', { id: active.id }).catch(() => {});
      else if (request.current === active) setRecordingId(active.id);
    } catch (failure) {
      if (request.current !== active) return;
      request.current = null;
      if (active.leaving) return;
      setPending(false);
      setStatus('');
      setError(typeof failure === 'string' ? failure : 'Unable to start the recording.');
    }
  }

  async function cancel() {
    const active = request.current;
    if (!active || recordingId === undefined) return;
    active.discard = true;
    setCanceling(true);
    setError('');
    try { await invoke('cancel_slowdown', { id: recordingId }); }
    catch (failure) {
      if (request.current !== active) return;
      active.discard = false;
      setCanceling(false);
      setError(typeof failure === 'string' ? failure : 'Unable to cancel the recording.');
    }
  }

  function showTimeline(slot: CaptureSlot) {
    setShowing(slot);
    setSelected(undefined);
  }

  function clear() {
    setRecordings({});
    showTimeline('before');
    setStatus('Recordings cleared.');
    setError('');
  }

  return (
    <section className="panel" aria-labelledby="slowdown-title">
      <header className="panel-header action-header">
        <div><h2 id="slowdown-title">Record slowdown</h2><p>Record the same activity before and after one change. Each recording takes about 30 seconds and stays in this app session.</p></div>
        {supported && <div className="toolbar">
          <button className="button primary" disabled={pending} onClick={() => void start(next)}>{after ? 'Replace after' : before ? 'Record after' : 'Record before'}</button>
          {before && <button className="button" disabled={pending} onClick={() => void start('before')}>{after ? 'Start new comparison' : 'Replace before'}</button>}
          {before && <button className="button" disabled={pending} onClick={clear}>Clear recordings</button>}
          {pending && <button className="button" disabled={recordingId === undefined || canceling} onClick={() => void cancel()}>{canceling ? 'Canceling…' : 'Cancel recording'}</button>}
        </div>}
      </header>
      {!supported && <p className="action-note">{platform === undefined ? 'Waiting for platform information.' : 'Slowdown recording is unavailable on this platform.'}</p>}
      <p className="action-note slowdown-status" role="status">{status}</p>
      {error && <p className="action-note" role="alert">{error}</p>}
      {before && !after && <p className="action-note">Make one change, then repeat the same activity for After. You can visit other sections and come back.</p>}
      {before && after && <SlowdownComparison before={before} after={after} linux={linux} />}
      {capture && capture.samples.length > 0 && <>
        <div className="panel-actions slowdown-timelines" role="group" aria-label="Inspect a recording timeline">
          {before && <button className="button" aria-pressed={showing === 'before'} onClick={() => showTimeline('before')}>Before timeline</button>}
          {after && <button className="button" aria-pressed={showing === 'after'} onClick={() => showTimeline('after')}>After timeline</button>}
        </div>
        <CaptureReport capture={capture} selected={selected ?? busiestSample(capture)} onSelect={setSelected} linux={linux} />
      </>}
    </section>
  );
}

function busiestSample(capture: SlowdownCapture) {
  return capture.samples.reduce((best, candidate, index) =>
    (candidate.cpu_percent ?? -1) > (capture.samples[best]?.cpu_percent ?? -1) ? index : best, 0);
}

function CaptureReport({ capture, selected, onSelect, linux }: { capture: SlowdownCapture; selected: number; onSelect: (value: number) => void; linux: boolean }) {
  const sample = capture.samples[selected];
  const x = (elapsed: number) => 10 + elapsed / Math.max(capture.elapsed_ms, 1) * 580;
  const y = (cpu: number) => 102 - Math.min(100, Math.max(0, cpu)) * .92;
  const cpuPath = capture.samples.map(({ cpu_percent, elapsed_ms }, i) => {
    if (cpu_percent == null) return '';
    return `${capture.samples[i - 1]?.cpu_percent == null ? 'M' : 'L'}${x(elapsed_ms)} ${y(cpu_percent)}`;
  }).join(' ');
  const rows = [
    ['CPU', metric(sample.cpu_percent, '%')],
    ['Available RAM', formatBytes(sample.available_memory_bytes)],
    ...(linux ? [
      ['Memory stall time', metric(sample.memory_pressure_percent, '%')],
      ['I/O stall time', metric(sample.io_pressure_percent, '%')],
      ['Pages read from swap', metric(sample.swap_pages_in_per_sec, ' pages/s')],
    ] : [
      ['Committed memory', `${formatBytes(sample.committed_memory_bytes)} / ${formatBytes(sample.commit_limit_bytes)}`],
      ['Pages read from disk', metric(sample.pages_input_per_sec, ' pages/s')],
    ]),
    ['Average disk read latency', metric(sample.disk_read_latency_ms, ' ms')],
    ['Average disk write latency', metric(sample.disk_write_latency_ms, ' ms')],
  ];
  return (
    <div>
      <p className="action-note">{metric(capture.elapsed_ms / 1000, ' s')} recorded · {capture.sample_count} samples</p>
      <div className="chart">
        {cpuPath && <svg viewBox="0 0 600 112" role="img" aria-label="CPU activity during the recording on a zero to one hundred percent scale">
          <path className="chart-grid" d="M0 10h600M0 56h600M0 102h600" />
          <path className="chart-line" d={cpuPath} />
          {sample.cpu_percent != null && <circle className="chart-point" cx={x(sample.elapsed_ms)} cy={y(sample.cpu_percent)} r="4" />}
        </svg>}
        <label className="chart-scrub">Inspect interval<input type="range" min={0} max={capture.samples.length - 1} value={selected}
          aria-valuetext={metric(sample.elapsed_ms / 1000, ' seconds into recording')} onChange={(event) => onSelect(Number(event.target.value))} /></label>
        <output className="chart-reading">{metric(sample.elapsed_ms / 1000, ' s')} <span>· {metric(sample.interval_ms / 1000, ' s')} interval</span></output>
      </div>
      <dl className="details">{rows.map(([name, value]) => <div key={name}><dt>{name}</dt><dd>{value}</dd></div>)}</dl>
      <p className="action-note">{linux ? 'Memory and I/O stall time show how much of the interval had at least one task waiting. Disk latency covers supported whole physical disks.' : 'Disk latency covers all disks.'} A disk latency reading requires completed operations during the interval.</p>
      <div className="action-note slowdown-processes">
        <h3>Top CPU processes in this interval</h3>
        {sample.top_processes?.length ? <ul className="process-list">{sample.top_processes.map((process) =>
          <li className="startup-row" key={process.pid}><span>{process.name ?? 'Process'} <span className="quiet">PID {process.pid}</span></span><strong>{metric(process.cpu_percent, '%')}</strong></li>)}</ul>
          : <p>{sample.top_processes ? 'No readable processes reported measurable activity.' : 'Per-process CPU was unavailable.'}</p>}
      </div>
    </div>
  );
}
