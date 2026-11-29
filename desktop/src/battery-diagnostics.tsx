import { invoke } from '@tauri-apps/api/core';
import { useEffect, useState } from 'react';
import type { BatteryPowerSample, SleepStudySave } from './contracts';

const watts = new Intl.NumberFormat(undefined, { maximumFractionDigits: 3 });

function powerReading(value: number | null) {
  if (value == null) return 'Rate unavailable';
  if (value === 0) return '0 W';
  return `${watts.format(Math.abs(value))} W ${value < 0 ? 'discharging' : 'charging'}`;
}

export function BatteryDiagnostics({ windows }: { windows: boolean }) {
  const [sample, setSample] = useState<BatteryPowerSample>();
  const [reading, setReading] = useState(false);
  const [sampleError, setSampleError] = useState('');
  const [saving, setSaving] = useState(false);
  const [report, setReport] = useState<SleepStudySave>();
  const [reportError, setReportError] = useState('');

  useEffect(() => {
    if (!reading) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      try {
        const next = await invoke<BatteryPowerSample>('sample_battery_power');
        if (cancelled) return;
        setSample(next);
        if (next.coverage === 'absent') setReading(false);
        else timer = setTimeout(() => void poll(), 4000);
      } catch (error) {
        if (cancelled) return;
        setSampleError(typeof error === 'string' ? error : 'The battery power reading is unavailable.');
        setReading(false);
      }
    }
    function pauseWhenHidden() {
      if (!document.hidden) return;
      cancelled = true;
      clearTimeout(timer);
      setReading(false);
    }
    document.addEventListener('visibilitychange', pauseWhenHidden);
    void poll();
    return () => {
      cancelled = true;
      clearTimeout(timer);
      document.removeEventListener('visibilitychange', pauseWhenHidden);
    };
  }, [reading]);

  async function saveSleepStudy() {
    setSaving(true);
    setReport(undefined);
    setReportError('');
    try {
      setReport(await invoke<SleepStudySave>('save_sleepstudy_report'));
    } catch (error) {
      setReportError(typeof error === 'string' ? error : 'The SleepStudy report could not be saved.');
    } finally {
      setSaving(false);
    }
  }

  return <>
    <section className="panel" aria-labelledby="battery-power-title">
      <header className="panel-header action-header">
        <div><h2 id="battery-power-title">Battery power</h2><p>Watch the current charge or discharge rate while this view is open.</p></div>
        <button className="button" onClick={() => {
          if (!reading) { setSample(undefined); setSampleError(''); }
          setReading(!reading);
        }}>{reading ? 'Stop sampling' : 'Watch battery power'}</button>
      </header>
      {sampleError && <p className="action-note" role="alert">{sampleError}</p>}
      {reading && !sample && <p className="action-note" role="status">Reading…</p>}
      {sample && <div aria-live="polite">
        {!reading && sample.batteries.length > 0 && <p className="action-note">Last reading</p>}
        {sample.batteries.length > 0 && <dl className="details">{sample.batteries.map(({ id, watts }) => (
          <div key={id}><dt>{id === 'system-battery' ? 'System battery' : `Battery ${id.slice('battery-'.length)}`}</dt><dd>{powerReading(watts)}</dd></div>
        ))}</dl>}
        {sample.coverage === 'absent' && <p className="action-note">No battery was detected.</p>}
        {sample.coverage === 'unavailable' && <p className="action-note">The system could not supply a battery power reading.</p>}
        {sample.coverage === 'partial' && <p className="action-note">Some battery rates were unavailable.</p>}
        {sample.batteries.some(({ watts }) => watts != null) && <p className="action-note">
          {sample.source === 'windows.system_battery_state' ? 'Reported by Windows system battery state.' : `Measured by the ${windows ? 'Windows battery' : 'Linux power supply'} driver.`}
        </p>}
      </div>}
    </section>
    {windows && <section className="panel" aria-labelledby="sleepstudy-title">
      <header className="panel-header action-header">
        <div><h2 id="sleepstudy-title">Windows SleepStudy</h2><p>Save the Windows report on Modern Standby sessions, energy use, and background activity.</p></div>
        <button className="button" disabled={saving} onClick={() => void saveSleepStudy()}>{saving ? 'Preparing…' : 'Save SleepStudy report'}</button>
      </header>
      {reportError && <p className="action-note" role="alert">{reportError}</p>}
      {report?.status === 'unsupported' && <p className="action-note" role="status">SleepStudy requires Windows Modern Standby, which this machine does not report.</p>}
      {report?.status === 'administrator_required' && <div className="action-note" role="status">
        <p>Windows requires administrator permissions to generate SleepStudy. Open PowerShell as administrator and run this command to save the report to your user folder.</p>
        <code>powercfg /sleepstudy /output "$env:USERPROFILE\sleepstudy-report.html"</code>
      </div>}
      {report?.status === 'saved' && <p className="action-note" role="status">Saved {report.file_name}. Open the report in your browser to review the sessions.</p>}
    </section>}
  </>;
}
