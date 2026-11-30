import { invoke } from '@tauri-apps/api/core';
import { useCallback, useEffect, useState, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { CleanupPanel, ProcessPanel } from './action-panels';
import { BatteryDiagnostics } from './battery-diagnostics';
import { FolderUsagePanel } from './folder-usage-panel';
import { HistoryPanel } from './history-panel';
import { LinuxHealthPanel } from './linux-health-panel';
import { SlowdownPanel, type SlowdownRecordings, type SlowdownRecordingState } from './slowdown-panel';
import { StartupPanel } from './startup-panel';
import type { BatteryDetail, DashboardSnapshot, DriveDetail, Observation } from './contracts';
import { displayHealth, formatBytes as bytes, formatPercent as rate, friendly, getVolume } from './display';
import icon from '../src-tauri/icons/icon.png';
import './styles.css';

const sections = ['Overview', 'History', 'Storage', 'Battery', 'Performance', 'Processes', 'Startup & Background'] as const;
type Section = (typeof sections)[number];
type Glyph = Section | 'Refresh' | 'Export' | 'Arrow' | 'Check' | 'Warning';

const paths: Record<Glyph, ReactNode> = {
  Overview: <><rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/><rect x="14" y="14" width="7" height="7" rx="1"/></>,
  History: <><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></>,
  Storage: <><rect x="3" y="5" width="18" height="14" rx="2"/><path d="M3 13h18m-14 3h1m4 0h1"/></>,
  Battery: <><rect x="2" y="7" width="18" height="10" rx="2"/><path d="M22 10v4M6 11v2m4-2v2m4-2v2"/></>,
  Performance: <path d="M2 12h5l3-7 4 14 3-7h5"/>,
  Processes: <><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M7 8h1m3 0h6M7 12h1m3 0h6M7 16h1m3 0h6"/></>,
  'Startup & Background': <><path d="M12 3v8m-5-6a8 8 0 1 0 10 0"/></>,
  Refresh: <><path d="M20 7v5h-5M4 17v-5h5"/><path d="M20 12a8 8 0 0 0-13-6M4 12a8 8 0 0 0 13 6"/></>,
  Export: <path d="M12 3v12m-4-4 4 4 4-4M4 16v5h16v-5"/>,
  Arrow: <path d="M8 4l8 8-8 8"/>,
  Check: <path d="m5 12 4 4L19 6"/>,
  Warning: <><path d="M10.5 4.4l-8 14A1.1 1.1 0 0 0 3.4 20h17.2a1.1 1.1 0 0 0 .9-1.6l-8-14a1.7 1.7 0 0 0-3 0Z"/><path d="M12 9v4m0 3h.01"/></>,
};

function Icon({ name, size = 18 }: { name: Glyph; size?: number }) {
  return <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">{paths[name]}</svg>;
}

const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
const time = new Intl.DateTimeFormat(undefined, { timeStyle: 'short' });
const unknown = 'Unavailable';

function memoryLabel(sample?: Observation) {
  return sample?.unit === 'percent' ? 'Memory pressure' : 'Available memory';
}

function memoryValue(sample?: Observation) {
  return sample?.unit === 'percent' ? rate(sample.value) : bytes(sample?.value);
}

function count(value?: number | null, suffix = '') {
  return value == null ? unknown : `${number.format(value)}${suffix}`;
}

function capacity(value: number | null, unit: string | null) {
  if (value == null || !unit) return unknown;
  switch (unit) {
    case 'milliwatt_hours': return count(value / 1000, ' Wh');
    case 'microwatt_hours': return count(value / 1000000, ' Wh');
    case 'microamp_hours': return count(value / 1000, ' mAh');
    default: return count(value, ` ${unit.replaceAll('_', ' ')}`);
  }
}

function mediaName(drive?: DriveDetail) {
  const kind = drive?.kind;
  return kind === 'ssd' ? 'SSD' : kind === 'hdd' ? 'Hard drive' : 'Media type unavailable';
}

function MetricCard({ heading, value, detail, glyph, onClick, meter }: {
  heading: string;
  value: string;
  detail: string;
  glyph: Glyph;
  onClick: () => void;
  meter?: number | null;
}) {
  return (
    <button className="metric-card" onClick={onClick}>
      <span className="metric-heading"><Icon name={glyph} />{heading}<span className="metric-arrow"><Icon name="Arrow" size={14} /></span></span>
      <strong className={value === unknown ? 'unavailable' : undefined}>{value}</strong>
      {meter != null && <progress className="meter" aria-label={heading} max={100} value={Math.min(100, Math.max(0, meter))} />}
      <span className="quiet">{detail}</span>
    </button>
  );
}

function Details({ rows }: { rows: [string, string][] }) {
  return <dl className="details">{rows.map(([label, value]) => <div key={label}><dt>{label}</dt><dd className={value === unknown ? 'quiet' : ''}>{value}</dd></div>)}</dl>;
}

function Panel({ title, description, children }: { title: string; description?: string; children: ReactNode }) {
  return <section className="panel"><header className="panel-header"><h2>{title}</h2>{description && <p>{description}</p>}</header>{children}</section>;
}

function DeviceSelector({ options, selected, onSelect }: { options: { id: string; name: string }[]; selected: string; onSelect: (id: string) => void }) {
  if (options.length <= 1) return null;
  return (
    <label className="device-picker">
      <span>Device</span>
      <select value={selected} onChange={(event) => onSelect(event.target.value)}>
        {options.map(({ id, name }) => <option key={id} value={id}>{name}</option>)}
      </select>
    </label>
  );
}

function Coverage({ source, coverage }: { source: string; coverage: string }) {
  return <p className="coverage"><span className="dot" />{friendly(coverage)} coverage <span aria-hidden="true">·</span> <code>{source}</code></p>;
}

function Overview({ snapshot, go }: { snapshot?: DashboardSnapshot; go: (section: Section, driveId?: string) => void }) {
  const volume = getVolume(snapshot);
  const battery = snapshot?.battery.batteries[0];
  const drive = snapshot?.storage.drives.find((item) => item.kind === 'ssd') ?? snapshot?.storage.drives[0];
  const memory = snapshot?.memory;
  const findings = snapshot?.check.data.findings;
  const hasCoverageGap = snapshot && (snapshot.check.status !== 'ok' || snapshot.storage.coverage !== 'complete' || !['complete', 'absent'].includes(snapshot.battery.coverage) || memory?.quality !== 'VALID');
  const batteryLabel = (snapshot?.battery.batteries.length ?? 0) > 1 ? 'Battery 1' : 'Battery';

  return (
    <>
      <div className="metric-grid">
        <MetricCard heading="System volume" value={bytes(volume?.numerator)} detail={volume?.denominator != null ? `${bytes(volume.denominator)} total` : 'Free space'} glyph="Storage" meter={volume?.value == null ? null : volume.value * 100} onClick={() => go('Storage')} />
        <MetricCard heading="Drive health" value={displayHealth(drive)} detail={drive?.name ?? 'Physical drive telemetry'} glyph="Storage" onClick={() => go('Storage', drive?.id)} />
        <MetricCard heading="SSD power cycles" value={drive?.kind === 'ssd' ? count(drive.power_cycles) : unknown} detail={drive?.kind === 'ssd' ? drive.name : 'Controller power-on count'} glyph="Storage" onClick={() => go('Storage', drive?.id)} />
        <MetricCard heading="Battery health" value={rate(battery?.health_percent)} detail={battery ? `${batteryLabel} full vs. design capacity` : 'Full vs. design capacity'} glyph="Battery" meter={battery?.health_percent} onClick={() => go('Battery')} />
        <MetricCard heading="Battery charge" value={rate(battery?.charge_percent)} detail={battery?.state ? friendly(battery.state) : snapshot?.battery.coverage === 'absent' ? 'No battery detected' : 'Current charge level'} glyph="Battery" meter={battery?.charge_percent} onClick={() => go('Battery')} />
        <MetricCard heading={memoryLabel(memory)} value={memoryValue(memory)} detail={memory?.unit === 'percent' ? 'Some tasks stalled, 10 s average' : 'Live native reading'} glyph="Performance" onClick={() => go('Performance')} />
      </div>
      <Panel title="Findings">
        {findings?.length ? <ul className="findings">{findings.map((item) => (
          <li key={`${item.rule_id}:${item.entity_id}`}>
            <span className="finding-icon"><Icon name="Warning" /></span>
            <div><strong>{item.summary}</strong><p>{item.next_step}</p></div>
            <button className="icon-button" title="View measurements" aria-label="View measurements" onClick={() => go(item.entity_id === 'system-volume' ? 'Storage' : 'Battery')}><Icon name="Arrow" size={16} /></button>
          </li>
        ))}</ul> : (
          <div className="empty-note"><Icon name="Check" /><p>{snapshot ? snapshot.check.status === 'error' ? 'No usable Machine Check readings.' : 'No conditions were flagged in the available measurements.' : 'Findings will appear after the first scan.'}</p></div>
        )}
      </Panel>
      {hasCoverageGap && <p className="page-note"><Icon name="Warning" size={16} /> Some devices did not report every measurement. The individual sections show what was available.</p>}
    </>
  );
}

function Storage({ snapshot, selected, setSelected, onCleaned }: { snapshot?: DashboardSnapshot; selected: string; setSelected: (id: string) => void; onCleaned: () => void }) {
  const [error, setError] = useState('');
  const [opening, setOpening] = useState(false);
  const drives = snapshot?.storage.drives ?? [];
  const drive = drives.find((item) => item.id === selected) ?? drives[0];
  const linuxDrive = drive?.linux;
  const driveDetails: [string, string][] = [];
  if (linuxDrive?.spare_percent != null) driveDetails.push(['Available spare', rate(linuxDrive.spare_percent)]);
  if (linuxDrive?.media_errors != null) driveDetails.push(['Media/data integrity errors', count(linuxDrive.media_errors)]);
  if (linuxDrive?.unsafe_shutdowns != null) driveDetails.push(['Unsafe shutdowns', count(linuxDrive.unsafe_shutdowns)]);
  if (linuxDrive?.smart_source) driveDetails.push(['SMART source', linuxDrive.smart_source]);
  if (linuxDrive?.smart_updated_seconds != null) driveDetails.push(['SMART last updated', new Date(linuxDrive.smart_updated_seconds * 1000).toLocaleString()]);
  if (linuxDrive?.temperature_source) driveDetails.push(['Temperature source', linuxDrive.temperature_source]);
  const volume = getVolume(snapshot);
  const maintenance = snapshot?.maintenance;
  const windows = maintenance?.platform === 'windows';
  const rootFilesystem = maintenance?.root_filesystem;
  let discard = unknown;
  if (rootFilesystem) {
    switch (rootFilesystem.discard) {
      case 'async': discard = 'Asynchronous'; break;
      case 'sync': discard = 'Synchronous'; break;
      case 'configured': discard = 'Configured'; break;
      default: discard = 'No mount option reported';
    }
  }

  async function openUtility() {
    setOpening(true);
    setError('');
    try { await invoke('open_storage_utility'); }
    catch (failure) { setError(actionError(failure, 'The system drive utility could not open.')); }
    finally { setOpening(false); }
  }

  return (
    <>
      <Panel title="System volume">
        <div className="volume-summary">
          <div><strong>{bytes(volume?.numerator)}</strong><span className="quiet"> free</span></div>
          {volume?.value != null && <progress className="meter" aria-label="System volume free space" max={1} value={volume.value} />}
          {volume?.denominator != null && <p className="quiet">{bytes(volume.denominator)} total</p>}
          {volume?.reason && <p className="quiet">{friendly(volume.reason)}</p>}
        </div>
      </Panel>
      <CleanupPanel onCleaned={onCleaned} />
      <FolderUsagePanel />
      <Panel title="Physical drives" description="Health and counters reported by each drive or the operating system.">
        {!!drive ? <>
          <DeviceSelector options={drives} selected={drive.id} onSelect={setSelected} />
          <div className="device-title"><Icon name="Storage" /><div><h3>{drive.name}</h3><p className="quiet">{mediaName(drive)}</p></div></div>
          <Details rows={[
            ['Reported health', displayHealth(drive)],
            ['Capacity', bytes(drive.capacity_bytes)],
            ['Wear used', rate(drive.wear_percent)],
            ['Temperature', count(drive.temperature_c, ' °C')],
            ['Power-on hours', count(drive.power_on_hours, ' h')],
            ['Power cycles', count(drive.power_cycles)],
            ['TRIM / discard', drive.trim_supported == null ? unknown : drive.trim_supported ? 'Supported' : 'Unsupported'],
            ...driveDetails,
          ]} />
          {linuxDrive && !linuxDrive.smart_source && <p className="quiet">Linux did not expose SMART data for this drive. Direct access may require permission to read the drive.</p>}
        </> : <p className="empty-note">{snapshot ? 'No physical drive readings were available.' : 'Waiting for drive inventory.'}</p>}
        {snapshot && <Coverage source={snapshot.storage.source} coverage={snapshot.storage.coverage} />}
      </Panel>
      <Panel title="Drive maintenance" description={windows ? 'Windows Optimize Drives handles SSD TRIM and hard-drive defragmentation.' : 'Linux uses filesystem discard for SSD maintenance.'}>
        {maintenance?.platform === 'linux' && <Details rows={[
          ['Root filesystem', rootFilesystem?.name ?? unknown],
          ['Online discard', discard],
          ['Periodic TRIM', maintenance.trim_schedule ? friendly(maintenance.trim_schedule) : unknown],
        ]} />}
        <div className="panel-actions">
          {maintenance?.utility_available
            ? <button className="button" disabled={opening} onClick={() => void openUtility()}><Icon name="Storage" />{windows ? 'Open Optimize Drives' : 'Open Disks'}</button>
            : <p className="quiet">{snapshot ? 'No supported desktop drive utility was detected.' : 'Checking for a native drive utility.'}</p>}
          {maintenance?.utility_available && <p className="quiet">Choose the drive and any maintenance in the system tool.</p>}
          {error && <p role="alert">{error}</p>}
        </div>
      </Panel>
    </>
  );
}

function Battery({ snapshot }: { snapshot?: DashboardSnapshot }) {
  const [selected, setSelected] = useState('');
  const batteries = snapshot?.battery.batteries ?? [];
  const battery = batteries.find((item) => item.id === selected) ?? batteries[0];
  const power = snapshot?.battery.power_source;
  const linuxBattery = battery?.linux;
  const linuxDetails: [string, string][] = [];
  if (linuxBattery?.remaining_energy_wh != null) linuxDetails.push(['Remaining energy', count(linuxBattery.remaining_energy_wh, ' Wh')]);
  if (linuxBattery?.remaining_charge_mah != null) linuxDetails.push(['Remaining charge', count(linuxBattery.remaining_charge_mah, ' mAh')]);
  if (linuxBattery?.voltage_v != null) linuxDetails.push(['Voltage', count(linuxBattery.voltage_v, ' V')]);
  if (linuxBattery?.design_voltage_v != null) linuxDetails.push(['Minimum design voltage', count(linuxBattery.design_voltage_v, ' V')]);
  if (linuxBattery?.temperature_c != null) linuxDetails.push(['Temperature', count(linuxBattery.temperature_c, ' °C')]);
  if (linuxBattery?.technology) linuxDetails.push(['Chemistry', linuxBattery.technology]);
  if (linuxBattery?.charge_start_percent != null) linuxDetails.push(['Charge start threshold', rate(linuxBattery.charge_start_percent)]);
  if (linuxBattery?.charge_end_percent != null) linuxDetails.push(['Charge end threshold', rate(linuxBattery.charge_end_percent)]);
  if (linuxBattery?.time_to_empty_seconds != null) linuxDetails.push(['Estimated time to empty', count(Math.ceil(linuxBattery.time_to_empty_seconds / 60), ' min')]);
  if (linuxBattery?.time_to_full_seconds != null) linuxDetails.push(['Estimated time to full', count(Math.ceil(linuxBattery.time_to_full_seconds / 60), ' min')]);
  return (
    <><Panel title="Battery readings">
      {battery ? <>
        <DeviceSelector options={batteries.map((item, index) => ({ id: item.id, name: `Battery ${index + 1}` }))} selected={battery.id} onSelect={setSelected} />
        <BatteryGauges battery={battery} />
        <Details rows={[
          ['Power source', power === 'ac' ? 'Plugged in' : power === 'battery' ? 'Battery' : unknown],
          ['Status', battery.state ? friendly(battery.state) : unknown],
          ['Charge cycles', linuxBattery && battery.cycle_count == null ? 'Not reported by the battery driver' : count(battery.cycle_count)],
          ['Full-charge capacity', capacity(battery.full_charge, battery.capacity_unit)],
          ['Design capacity', capacity(battery.design_capacity, battery.capacity_unit)],
          ...linuxDetails,
        ]} />
      </> : <p className="empty-note">{snapshot?.battery.coverage === 'absent' ? 'No battery detected on this machine.' : snapshot ? 'No battery readings were available.' : 'Waiting for battery measurements.'}</p>}
      {snapshot && <Coverage source={snapshot.battery.source} coverage={snapshot.battery.coverage} />}
    </Panel><BatteryDiagnostics windows={snapshot?.maintenance.platform === 'windows'} /></>
  );
}

function BatteryGauges({ battery }: { battery: BatteryDetail }) {
  return <div className="battery-gauges">{([['Current charge', battery.charge_percent], ['Capacity health', battery.health_percent]] as const).map(([label, value]) => (
    <div className="gauge" key={label}><span>{label}</span><strong>{rate(value)}</strong>{value != null && <progress className="meter" aria-label={label} max={100} value={Math.max(0, Math.min(100, value))} />}</div>
  ))}</div>;
}

function MemoryChart({ samples }: { samples: Observation[] }) {
  const [selected, setSelected] = useState<number | null>(null);
  const readings = samples.flatMap((sample) => sample.value == null ? [] : [{ sample, value: sample.value }]);
  if (readings.length === 0) return <p className="chart-empty">Start live sampling to see memory readings here.</p>;
  const values = readings.map(({ value }) => value);
  const minimum = Math.min(...values);
  const maximum = Math.max(...values);
  const points = readings.map(({ value }, index) => ({
    x: 9 + (index / Math.max(1, readings.length - 1)) * 582,
    y: maximum === minimum ? 56 : 10 + (1 - (value - minimum) / (maximum - minimum)) * 92,
  }));
  const highlighted = selected == null ? readings.length - 1 : Math.min(selected, readings.length - 1);
  const sample = readings[highlighted].sample;
  return (
    <div className="chart">
      <svg viewBox="0 0 600 112" role="img" aria-label={`${readings.length} memory samples, from ${memoryValue(readings[0].sample)} to ${memoryValue(readings[readings.length - 1].sample)}`}>
        <path className="chart-grid" d="M0 10h600M0 56h600M0 102h600" />
        <polyline className="chart-line" points={points.map(({ x, y }) => `${x},${y}`).join(' ')} />
        <circle className="chart-point" cx={points[highlighted].x} cy={points[highlighted].y} r="4" />
      </svg>
      <label className="chart-scrub">Inspect sample<input type="range" min={0} max={readings.length - 1} value={highlighted} onChange={(event) => setSelected(Number(event.target.value))} /></label>
      <output className="chart-reading">{memoryValue(sample)} <span>· {time.format(new Date(sample.sampled_at_utc))}</span></output>
    </div>
  );
}

function Performance({ initial, platform, openProcesses, recordings, setRecordings }: SlowdownRecordingState & { initial?: Observation; platform?: string; openProcesses: () => void }) {
  const [running, setRunning] = useState(false);
  const [samples, setSamples] = useState<Observation[]>([]);
  const [error, setError] = useState('');
  const current = samples[samples.length - 1] ?? initial;

  useEffect(() => {
    if (!running) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      try {
        const reading = await invoke<Observation>('read_memory');
        if (cancelled) return;
        setSamples((previous) => [...previous.slice(-29), reading]);
        setError(reading.quality === 'VALID' ? '' : friendly(reading.reason ?? unknown));
      } catch (failure) {
        if (cancelled) return;
        setError(actionError(failure, 'The memory reading is unavailable.'));
      }
      timer = setTimeout(() => void poll(), 1000);
    }
    void poll();
    return () => { cancelled = true; clearTimeout(timer); };
  }, [running]);

  return (
    <>
      <SlowdownPanel platform={platform} onStarted={() => setRunning(false)} recordings={recordings} setRecordings={setRecordings} />
      {platform === 'linux' && <LinuxHealthPanel />}
      <Panel title={memoryLabel(current)} description={current?.unit === 'percent' ? 'Percentage of time some tasks stalled on memory, averaged over 10 seconds.' : 'Physical memory currently available to the system.'}>
        <div className="performance-toolbar">
          <strong>{memoryValue(current)}</strong>
          <div className="toolbar">
            <button className="button" onClick={() => setRunning(!running)}><Icon name="Performance" />{running ? 'Stop live sampling' : 'Start live sampling'}</button>
            <button className="button" onClick={openProcesses}><Icon name="Processes" />Free up RAM</button>
          </div>
        </div>
        {!!error && <p className="panel-message" role="status">{error}</p>}
        <MemoryChart samples={samples} />
        {current && <p className="coverage"><span className="dot" /><code>{current.source}</code></p>}
      </Panel>
    </>
  );
}

const sectionCopy: Record<Section, string> = {
  Overview: 'Storage, battery, and memory readings from this machine.',
  History: 'Save a local snapshot, compare earlier measurements, and see your CPU baseline status.',
  Storage: 'Volume capacity, drive health, and your system’s maintenance tools.',
  Battery: 'Current charge, capacity health, and cycle counts when available.',
  Performance: 'Compare activity before and after a change, or watch memory in real time.',
  Processes: 'See what is running, how much RAM it uses, and its parent process where available.',
  'Startup & Background': 'See apps and tasks configured to run at startup or sign-in.',
};

function actionError(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

function App() {
  const [section, setSection] = useState<Section>('Overview');
  const [driveId, setDriveId] = useState('');
  const [snapshot, setSnapshot] = useState<DashboardSnapshot>();
  const [recordings, setRecordings] = useState<SlowdownRecordings>({});
  const [refreshing, setRefreshing] = useState(true);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState('');
  const [error, setError] = useState('');

  const refresh = useCallback(async () => {
    setRefreshing(true);
    setMessage('');
    setError('');
    try { setSnapshot(await invoke<DashboardSnapshot>('refresh_dashboard')); }
    catch (failure) { setError(actionError(failure, 'The dashboard could not refresh.')); }
    finally { setRefreshing(false); }
  }, []);

  useEffect(() => { void refresh(); }, [refresh]);

  function go(destination: Section, drive?: string) {
    if (drive) setDriveId(drive);
    setSection(destination);
  }

  async function save() {
    if (!snapshot) return;
    setSaving(true);
    setMessage('');
    setError('');
    try {
      const saved = await invoke<boolean>('save_dashboard', { sampledAtUtc: snapshot.check.sampled_at_utc });
      if (saved) setMessage('HTML report saved.');
    } catch (failure) { setError(actionError(failure, 'The report could not be saved.')); }
    finally { setSaving(false); }
  }

  return (
    <div className="application">
      <aside className="sidebar">
        <div className="brand"><img src={icon} width="34" height="34" alt="" /><span>Unfalter</span></div>
        <nav aria-label="Diagnostics">
          {sections.map((item) => <button key={item} aria-current={section === item ? 'page' : undefined} onClick={() => setSection(item)}><Icon name={item} />{item}</button>)}
        </nav>
        <div className="sidebar-footer">
          {snapshot?.maintenance.platform === 'windows'
            ? <button className="button sidebar-monitor" onClick={() => void invoke('open_system_monitor').catch((failure) => setError(actionError(failure, 'The system monitor could not open.')))}><Icon name="Performance" size={16} />System monitor</button>
            : <><span className="dot" /> Local diagnostics</>}
        </div>
      </aside>
      <main>
        <header className="page-header">
          <div><h1>{section}</h1><p>{sectionCopy[section]}</p></div>
          <div className="toolbar">
            <button className="button" disabled={refreshing || saving} onClick={() => void refresh()}><Icon name="Refresh" size={16} />{refreshing ? 'Scanning…' : 'Refresh'}</button>
            <button className="button primary" disabled={!snapshot || refreshing || saving} onClick={() => void save()}><Icon name="Export" size={16} />{saving ? 'Saving…' : 'Export HTML'}</button>
          </div>
        </header>
        <div className="scan-bar" role="status">
          <span className="dot" />{refreshing ? 'Reading this machine…' : snapshot ? <>Last scan <time dateTime={snapshot.check.sampled_at_utc}>{time.format(new Date(snapshot.check.sampled_at_utc))}</time></> : 'No snapshot yet'}
          {message && <span className="saved"><Icon name="Check" size={15} />{message}</span>}
        </div>
        {error && <p className="alert" role="alert"><Icon name="Warning" />{error}</p>}
        <div key={section} className="view">
          {section === 'Overview' && <Overview snapshot={snapshot} go={go} />}
          {section === 'History' && <HistoryPanel sampledAtUtc={snapshot?.check.sampled_at_utc} refreshing={refreshing} />}
          {section === 'Storage' && <Storage snapshot={snapshot} selected={driveId} setSelected={setDriveId} onCleaned={() => void refresh()} />}
          {section === 'Battery' && <Battery snapshot={snapshot} />}
          {section === 'Performance' && <Performance initial={snapshot?.memory} platform={snapshot?.maintenance.platform} openProcesses={() => go('Processes')} recordings={recordings} setRecordings={setRecordings} />}
          {section === 'Processes' && <ProcessPanel onStopped={() => void refresh()} memorySummary={snapshot?.memory.quality === 'VALID' ? `${memoryValue(snapshot.memory)} · ${memoryLabel(snapshot.memory)}` : undefined} />}
          {section === 'Startup & Background' && <StartupPanel openProcesses={() => go('Processes')} />}
        </div>
      </main>
    </div>
  );
}

const root = document.getElementById('root');
if (root) createRoot(root).render(<App />);
