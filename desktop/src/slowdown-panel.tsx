import { Channel, invoke } from '@tauri-apps/api/core';
import { useEffect, useRef, useState } from 'react';
import type { SlowdownCapture } from './contracts';
import { formatBytes } from './display';

type CaptureResult =
  | { status: 'completed'; capture: SlowdownCapture }
  | { status: 'canceled' }
  | { status: 'failed'; message: string };

type Request = { id?: number; leaving: boolean };
const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });

function metric(value: number | null | undefined, unit: string) {
  return value == null ? 'Unavailable' : `${number.format(value)}${unit}`;
}

export function SlowdownPanel({ platform, onStarted }: { platform?: string; onStarted: () => void }) {
  const request = useRef<Request | null>(null);
  const [pending, setPending] = useState(false);
  const [recordingId, setRecordingId] = useState<number>();
  const [canceling, setCanceling] = useState(false);
  const [capture, setCapture] = useState<SlowdownCapture>();
  const [selected, setSelected] = useState(0);
  const [status, setStatus] = useState('');
  const [error, setError] = useState('');
  const supported = platform === 'windows';

  useEffect(() => () => {
    const active = request.current;
    if (!active) return;
    active.leaving = true;
    if (active.id !== undefined) void invoke('cancel_slowdown', { id: active.id }).catch(() => {});
  }, []);

  async function start() {
    if (request.current) return;
    const active: Request = { leaving: false };
    request.current = active;
    setPending(true);
    setCapture(undefined);
    setError('');
    setStatus('Recording. Reproduce the slowdown now.');
    const result = new Channel<CaptureResult>();
    result.onmessage = (message) => {
      if (request.current !== active) return;
      request.current = null;
      if (active.leaving) return;
      setPending(false);
      setCanceling(false);
      setRecordingId(undefined);
      if (message.status === 'completed') {
        setCapture(message.capture);
        setSelected(busiestSample(message.capture));
        setStatus('Recording complete.');
      } else if (message.status === 'canceled') {
        setStatus('Recording canceled.');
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
    if (recordingId === undefined) return;
    setCanceling(true);
    setError('');
    try { await invoke('cancel_slowdown', { id: recordingId }); }
    catch (failure) {
      setCanceling(false);
      setError(typeof failure === 'string' ? failure : 'Unable to cancel the recording.');
    }
  }

  return (
    <section className="panel" aria-labelledby="slowdown-title">
      <header className="panel-header action-header">
        <div><h2 id="slowdown-title">Record slowdown</h2><p>Sample CPU, memory, and disk activity for about 30 seconds. The recording stays in this view.</p></div>
        {supported && <div className="toolbar">
          <button className="button primary" disabled={pending} onClick={() => void start()}>Start recording</button>
          {pending && <button className="button" disabled={recordingId === undefined || canceling} onClick={() => void cancel()}>{canceling ? 'Canceling…' : 'Cancel recording'}</button>}
        </div>}
      </header>
      {!supported && <p className="action-note">{platform === undefined ? 'Waiting for platform information.' : 'Slowdown recording is available on Windows. Linux collection is pending.'}</p>}
      {status && <p className="action-note" role="status">{status}</p>}
      {error && <p className="action-note" role="alert">{error}</p>}
      {capture && capture.samples.length > 0 && <CaptureReport capture={capture} selected={selected} onSelect={setSelected} />}
    </section>
  );
}

function busiestSample(capture: SlowdownCapture) {
  return capture.samples.reduce((best, candidate, index) =>
    (candidate.cpu_percent ?? -1) > (capture.samples[best]?.cpu_percent ?? -1) ? index : best, 0);
}

function CaptureReport({ capture, selected, onSelect }: { capture: SlowdownCapture; selected: number; onSelect: (value: number) => void }) {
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
    ['Committed memory', `${formatBytes(sample.committed_memory_bytes)} / ${formatBytes(sample.commit_limit_bytes)}`],
    ['Pages read from disk', metric(sample.pages_input_per_sec, ' pages/s')],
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
      <p className="action-note">Disk latency covers all disks. A reading requires a working counter and completed operations during the interval.</p>
      <div className="action-note slowdown-processes">
        <h3>Top CPU processes in this interval</h3>
        {sample.top_processes?.length ? <ul className="process-list">{sample.top_processes.map((process) =>
          <li className="startup-row" key={process.pid}><span>{process.name ?? 'Process'} <span className="quiet">PID {process.pid}</span></span><strong>{metric(process.cpu_percent, '%')}</strong></li>)}</ul>
          : <p>{sample.top_processes ? 'No readable processes reported measurable activity.' : 'Per-process CPU was unavailable.'}</p>}
      </div>
    </div>
  );
}
