import { invoke } from '@tauri-apps/api/core';
import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import type { MachineCheck, Observation, Quality } from './contracts';
import icon from '../src-tauri/icons/icon.png';
import './styles.css';

const percentage = new Intl.NumberFormat(undefined, {
  style: 'percent',
  maximumFractionDigits: 1,
});

const sampleTime = new Intl.DateTimeFormat(undefined, {
  dateStyle: 'medium',
  timeStyle: 'medium',
});

const coverage: Record<Quality, string> = {
  VALID: 'Measured',
  ABSENT: 'Not detected',
  UNSUPPORTED: 'Unsupported',
  DENIED: 'Permission denied',
  INVALID: 'Invalid reading',
  UNAVAILABLE: 'Unavailable',
};

const checkCoverage: Record<MachineCheck['status'], string> = {
  ok: 'Check complete',
  partial: 'Some measurements unavailable',
  error: 'Could not measure this machine',
};

function readingName(item: Observation) {
  if (item.metric_id === 'volume.available_ratio') return 'System drive free space';
  if (item.metric_id === 'battery.full_charge_ratio') {
    return `Battery capacity (${item.entity_id.replace('battery-', 'battery ')})`;
  }
  return item.metric_id;
}

function Evidence({ observations }: { observations: Observation[] }) {
  return (
    <section className="panel" aria-labelledby="evidence-title">
      <h2 id="evidence-title">Measurements</h2>
      <ul className="readings">
        {observations.map((item) => (
          <li className="reading" key={item.id}>
            <div>
              <h3>{readingName(item)}</h3>
              <small>{item.source}</small>
            </div>
            <div className="reading-value">
              {item.quality === 'VALID' && item.value !== undefined
                ? <strong>{percentage.format(item.value)}</strong>
                : <strong>{coverage[item.quality]}</strong>}
              {item.reason && <small>{item.reason.replaceAll('_', ' ')}</small>}
            </div>
          </li>
        ))}
      </ul>
    </section>
  );
}

function Results({ check }: { check: MachineCheck }) {
  return (
    <>
      <div className="sample">
        <p className={`sample-status ${check.status}`}>{checkCoverage[check.status]}</p>
        <time dateTime={check.sampled_at_utc}>{sampleTime.format(new Date(check.sampled_at_utc))}</time>
      </div>
      {check.failure && <p className="notice error" role="alert">{check.failure.message}</p>}
      <section className="panel" aria-labelledby="findings-title">
        <h2 id="findings-title">Findings</h2>
        {check.data.findings.length > 0 ? (
          <ul className="findings">
            {check.data.findings.map((finding) => (
              <li key={`${finding.rule_id}:${finding.entity_id}`}>
                <h3>{finding.summary}</h3>
                <p>{finding.next_step}</p>
              </li>
            ))}
          </ul>
        ) : (
          <p className="quiet">
            {check.status === 'error'
              ? 'There was no usable evidence for an assessment.'
              : 'No issues were flagged in the available measurements.'}
          </p>
        )}
      </section>
      <Evidence observations={check.data.observations} />
    </>
  );
}

function App() {
  const [check, setCheck] = useState<MachineCheck>();
  const [pending, setPending] = useState<'checking' | 'saving'>();
  const [status, setStatus] = useState('');
  const [announcement, setAnnouncement] = useState('');
  const [error, setError] = useState('');

  async function runCheck() {
    if (pending) return;
    setPending('checking');
    setStatus('Reading storage and battery data…');
    setAnnouncement('');
    setError('');
    try {
      const result = await invoke<MachineCheck>('run_machine_check');
      setCheck(result);
      setAnnouncement(checkCoverage[result.status]);
      setStatus('');
    } catch (cause) {
      setStatus('');
      setError(typeof cause === 'string' ? cause : 'Machine Check could not finish.');
    } finally {
      setPending(undefined);
    }
  }

  async function saveReport(current: MachineCheck) {
    if (pending) return;
    setPending('saving');
    setStatus('');
    setAnnouncement('');
    setError('');
    try {
      const saved = await invoke<boolean>('save_machine_check', { sampledAtUtc: current.sampled_at_utc });
      if (saved) setStatus('HTML report saved.');
    } catch (cause) {
      setError(typeof cause === 'string' ? cause : 'The report could not be saved.');
    } finally {
      setPending(undefined);
    }
  }

  return (
    <>
      <header className="topbar">
        <img src={icon} width="30" height="30" alt="" />
        <span>Unfalter</span>
      </header>
      <main>
        <header className="intro">
          <h1>Machine Check</h1>
          <p>See how much space is free on your system drive and how much charge your battery can still hold.</p>
          <div className="actions">
            <button className="primary" aria-disabled={pending !== undefined} onClick={() => void runCheck()}>
              {pending === 'checking' ? 'Checking…' : check ? 'Run again' : 'Run Machine Check'}
            </button>
            {check && (
              <button aria-disabled={pending !== undefined} onClick={() => void saveReport(check)}>
                {pending === 'saving' ? 'Saving…' : 'Save HTML report'}
              </button>
            )}
          </div>
        </header>
        <div className="feedback" role="status">{status}</div>
        <div className="sr-only" role="status">{announcement}</div>
        {error && <p className="notice error" role="alert">{error}</p>}
        {check && <Results check={check} />}
      </main>
    </>
  );
}

const root = document.getElementById('root');
if (root) createRoot(root).render(<App />);
