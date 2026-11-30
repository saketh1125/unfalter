import { invoke } from '@tauri-apps/api/core';
import { useState } from 'react';
import type { LinuxHealth, LinuxMemory } from './contracts';
import { formatBytes, formatPercent } from './display';

function memoryValue(memory: LinuxMemory | null, available: boolean) {
  if (!memory) return 'Unavailable';
  if (memory.total_bytes === 0) return 'None configured';
  const bytes = available ? memory.available_bytes : memory.total_bytes - memory.available_bytes;
  return `${formatBytes(bytes)} of ${formatBytes(memory.total_bytes)} ${available ? 'available' : 'used'}`;
}

export function LinuxHealthPanel() {
  const [health, setHealth] = useState<LinuxHealth>();
  const [reading, setReading] = useState(false);
  const [error, setError] = useState('');

  async function readHealth() {
    setReading(true);
    setError('');
    try { setHealth(await invoke<LinuxHealth>('read_linux_health')); }
    catch { setError('The Linux system health check did not finish.'); }
    finally { setReading(false); }
  }

  const pressures = health && [
    ['CPU pressure', formatPercent(health.cpu_pressure_percent)],
    ['Memory pressure', formatPercent(health.memory_pressure_percent)],
    ['I/O pressure', formatPercent(health.io_pressure_percent)],
  ];
  const zram = health?.zram;

  return <section className="panel" aria-labelledby="linux-health-title">
    <header className="panel-header action-header">
      <div><h2 id="linux-health-title">Linux system health</h2><p>Read kernel pressure, memory, swap, and available thermal readings.</p></div>
      <button className="button" disabled={reading} onClick={() => void readHealth()}>{reading ? 'Reading…' : health ? 'Refresh readings' : 'Read system health'}</button>
    </header>
    {error && <p className="action-note" role="alert">{error}</p>}
    {health && <>
      <dl className="details">
        {pressures?.map(([name, value]) => <div key={name}><dt>{name}</dt><dd>{value}</dd></div>)}
        <div><dt>Physical RAM</dt><dd>{memoryValue(health.memory, true)}</dd></div>
        <div><dt>Swap</dt><dd>{memoryValue(health.swap, false)}</dd></div>
        <div><dt>Active zram swap devices</dt><dd>{zram?.swap_devices ?? 'Unavailable'}</dd></div>
        {!!zram?.swap_devices && <>
          <div><dt>Uncompressed data in zram</dt><dd>{formatBytes(zram.original_bytes)}</dd></div>
          <div><dt>RAM allocated to zram</dt><dd>{formatBytes(zram.resident_bytes)}</dd></div>
        </>}
        <div><dt>Thermal sensor</dt><dd>{health.temperature_c == null ? 'Unavailable' : `${health.temperature_c.toFixed(1)} °C · ${health.temperature_source === 'linux.hwmon' ? 'hwmon' : 'thermal zone'}`}</dd></div>
        <div><dt>Power profile</dt><dd>{health.power_profile ?? 'Unavailable'}</dd></div>
        <div><dt>CPU governor</dt><dd>{health.cpu_governor ?? 'Unavailable'}</dd></div>
      </dl>
      <p className="action-note">Pressure is the share of time at least one task was waiting for that resource, averaged over the last 10 seconds.</p>
    </>}
  </section>;
}
