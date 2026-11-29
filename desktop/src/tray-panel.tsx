import { invoke } from '@tauri-apps/api/core';
import { useCallback, useEffect, useState } from 'react';
import type { DashboardSnapshot, QuickActivity } from './contracts';
import { displayHealth, formatBytes as bytes, formatPercent as percent, getVolume } from './display';
import icon from '../src-tauri/icons/icon.png';

const number = new Intl.NumberFormat();

function uptime(seconds: number) {
  const days = Math.floor(seconds / 86_400);
  const hours = Math.floor((seconds % 86_400) / 3_600);
  const minutes = Math.floor((seconds % 3_600) / 60);
  return days ? `${days}d ${hours}h` : hours ? `${hours}h ${minutes}m` : `${minutes}m`;
}

function Reading({ name, value, detail, meter, extra }: {
  name: string;
  value: string;
  detail: string;
  meter?: number | null;
  extra?: string;
}) {
  return <section className="tray-reading">
    <h2>{name}</h2>
    <strong>{value}</strong>
    {meter != null && <progress className="meter" aria-label={name} max={100} value={Math.max(0, Math.min(100, meter))} />}
    <p>{detail}</p>
    {extra && <p>{extra}</p>}
  </section>;
}

export function TrayPanel() {
  const [activity, setActivity] = useState<QuickActivity>();
  const [snapshot, setSnapshot] = useState<DashboardSnapshot>();
  const [readingLive, setReadingLive] = useState(true);
  const [readingSnapshot, setReadingSnapshot] = useState(true);
  const [actionError, setActionError] = useState('');
  const close = useCallback(() => {
    void invoke('dismiss_tray_panel').catch(() => setActionError('The system panel could not close.'));
  }, []);

  useEffect(() => {
    let disposed = false;
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      try {
        const next = await invoke<QuickActivity>('read_tray_activity');
        if (!disposed) setActivity(next);
      } catch {
        if (!disposed) setActivity(undefined);
      } finally {
        if (!disposed) {
          setReadingLive(false);
          timer = setTimeout(() => void poll(), 3000);
        }
      }
    }
    void poll();
    void invoke<DashboardSnapshot>('read_tray_snapshot')
      .then((next) => { if (!disposed) setSnapshot(next); })
      .catch(() => {})
      .finally(() => { if (!disposed) setReadingSnapshot(false); });
    function escape(event: KeyboardEvent) {
      if (event.key === 'Escape') close();
    }
    document.addEventListener('keydown', escape);
    return () => {
      disposed = true;
      clearTimeout(timer);
      document.removeEventListener('keydown', escape);
    };
  }, [close]);

  const volume = getVolume(snapshot);
  const memoryUsed = activity?.memory_total_bytes != null && activity.memory_available_bytes != null
    ? 100 * (activity.memory_total_bytes - activity.memory_available_bytes) / activity.memory_total_bytes
    : null;
  const drive = snapshot?.storage.drives.find((item) => item.kind === 'ssd') ?? snapshot?.storage.drives[0];
  const battery = snapshot?.battery.batteries[0];
  const batteryPresent = activity?.battery_present ?? (snapshot?.battery.coverage === 'absent' ? false : undefined);
  const charge = activity?.battery_percent ?? battery?.charge_percent;
  const power = activity?.power_source ?? snapshot?.battery.power_source;
  const source = power === 'ac' ? 'Plugged in' : power === 'battery' ? 'On battery' : 'Power source unavailable';
  const livePercent = (value?: number | null) => readingLive ? 'Reading…' : percent(value);

  return <main className="tray-panel">
    <header className="tray-header">
      <img src={icon} width="28" height="28" alt="" />
      <h1>System monitor</h1>
      <button className="icon-button" aria-label="Close system monitor" onClick={close}>×</button>
    </header>
    <div className="tray-readings">
      <Reading name="CPU" value={livePercent(activity?.cpu_percent)} meter={activity?.cpu_percent}
        detail={activity?.logical_processors != null ? `${number.format(activity.logical_processors)} logical processors` : 'Processor activity'} />
      <Reading name="GPU" value={livePercent(activity?.gpu_percent)} meter={activity?.gpu_percent} detail="Busiest graphics engine" />
      <Reading name="RAM" value={livePercent(memoryUsed)} meter={memoryUsed}
        detail={memoryUsed == null ? 'Physical memory in use' : `${bytes(activity?.memory_available_bytes)} available of ${bytes(activity?.memory_total_bytes)}`} />
      <Reading name="Storage" value={readingSnapshot ? 'Reading…' : bytes(volume?.numerator)}
        detail={volume?.denominator != null ? `Free of ${bytes(volume.denominator)} on system volume` : 'System volume free space'}
        meter={volume?.value == null ? null : volume.value * 100}
        extra={drive ? `${displayHealth(drive)}${drive.power_cycles == null ? '' : ` · ${number.format(drive.power_cycles)} power cycles`}` : undefined} />
      <Reading name="Battery" value={batteryPresent === false ? 'No battery' : readingLive && charge == null ? 'Reading…' : percent(charge)}
        meter={batteryPresent === false ? null : charge} detail={source}
        extra={battery?.health_percent != null ? `${percent(battery.health_percent)} health${battery.cycle_count == null ? '' : ` · ${number.format(battery.cycle_count)} cycles`}` : undefined} />
      <Reading name="System" value="Windows" detail={activity ? `Up ${uptime(activity.uptime_seconds)}` : 'Reading uptime…'} />
    </div>
    {actionError && <p className="tray-error" role="alert">{actionError}</p>}
    <footer className="tray-footer">
      <button className="button" onClick={() => void invoke('open_tray_dashboard').catch(() => setActionError('The dashboard could not open.'))}>Open dashboard</button>
    </footer>
  </main>;
}
