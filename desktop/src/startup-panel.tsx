import { invoke } from '@tauri-apps/api/core';
import { useCallback, useEffect, useState } from 'react';
import type { StartupCoverageStatus, StartupSnapshot, StartupSource, StartupState } from './contracts';
import { StartupRecoveryPanel } from './startup-recovery-panel';

const sourceName: Record<StartupSource, string> = {
  registry_user_run: 'Your account · Run registry',
  registry_user_run_once: 'Your account · RunOnce registry',
  registry_machine_run: 'All users · Run registry',
  registry_machine_run_once: 'All users · RunOnce registry',
  registry_machine_run32: 'All users · 32-bit Run registry',
  registry_machine_run_once32: 'All users · 32-bit RunOnce registry',
  startup_user_folder: 'Your account · Startup folder',
  startup_common_folder: 'All users · Startup folder',
  scheduled_logon_tasks: 'Task Scheduler · Sign-in triggers',
  xdg_user_autostart: 'Your account · XDG autostart',
  xdg_system_autostart: 'All users · XDG autostart',
  systemd_user_units: 'Your account · systemd user units',
};

const entryState: Record<StartupState, string> = {
  configured: 'Configured',
  enabled: 'Enabled',
  disabled: 'Disabled',
  unknown: 'Status unavailable',
};

const coverageState: Record<StartupCoverageStatus, string> = {
  available: 'Read',
  partial: 'Partially read',
  unavailable: 'Unavailable',
  unsupported: 'Unsupported',
};

const attributionDetail: Record<StartupCoverageStatus, string> = {
  available: 'Matches compare explicit executable paths in the Run registry or Startup folders with processes observed in your current Windows session.',
  partial: 'Some running processes could not be checked. Matches use explicit executable paths from the Run registry or Startup folders and processes observed in your Windows session.',
  unavailable: 'Running process evidence was unavailable during this scan.',
  unsupported: 'Running process matching is unavailable on this platform.',
};

let pendingScan: Promise<StartupSnapshot> | undefined;

function readStartup() {
  return pendingScan ??= invoke<StartupSnapshot>('read_startup').finally(() => { pendingScan = undefined; });
}

export function StartupPanel({ openProcesses }: { openProcesses: () => void }) {
  const [snapshot, setSnapshot] = useState<StartupSnapshot>();
  const [pending, setPending] = useState(true);
  const [opening, setOpening] = useState(false);
  const [scanError, setScanError] = useState('');
  const [settingsError, setSettingsError] = useState('');
  const [query, setQuery] = useState('');

  const refresh = useCallback(async () => {
    setPending(true);
    setScanError('');
    try { setSnapshot(await readStartup()); }
    catch (failure) {
      setSnapshot(undefined);
      setScanError(typeof failure === 'string' ? failure : 'Unable to read startup sources.');
    }
    finally { setPending(false); }
  }, []);

  useEffect(() => { void refresh(); }, [refresh]);

  async function openSettings() {
    setOpening(true);
    setSettingsError('');
    try { await invoke('open_startup_settings'); }
    catch (failure) { setSettingsError(typeof failure === 'string' ? failure : 'Unable to open Windows Startup Apps.'); }
    finally { setOpening(false); }
  }

  const hasSources = snapshot?.coverage.some(({ status }) => status !== 'unsupported');
  const hasWindowsSettings = snapshot?.coverage.some(({ source }) => source === 'registry_user_run') && hasSources;
  const search = query.trim().toLowerCase();
  const matches = snapshot?.entries.filter((entry) =>
    `${entry.name} ${sourceName[entry.source]}`.toLowerCase().includes(search)) ?? [];
  const runningMatches = matches.filter(({ evidence }) => evidence === 'running_executable_match').length;

  return <>
    <StartupRecoveryPanel refreshInventory={refresh} />
    <section className="panel" aria-labelledby="startup-title">
      <header className="panel-header action-header">
        <div><h2 id="startup-title">Startup sources</h2><p>Inspect startup and sign-in settings and check which configured executables are running.</p></div>
        <div className="toolbar">
          <button className="button" disabled={pending} onClick={() => void refresh()}>{pending ? 'Reading…' : 'Refresh sources'}</button>
          {hasWindowsSettings && <button className="button" disabled={opening} onClick={() => void openSettings()}>{opening ? 'Opening…' : 'Open Windows Startup Apps'}</button>}
          <button className="button" onClick={openProcesses}>View running processes</button>
        </div>
      </header>
      {scanError && <p className="action-note" role="alert">{scanError}</p>}
      {settingsError && <p className="action-note" role="alert">{settingsError}</p>}
      {snapshot && !hasSources && <p className="action-note">Startup inventory is unavailable on this platform.</p>}
      {hasSources && snapshot && <>
        {snapshot.entries.length > 0 && <div className="process-filters">
          <label>Search entries<input value={query} placeholder="Name or source" onChange={(event) => setQuery(event.target.value)} /></label>
        </div>}
        <p className="action-note" role="status">
          {matches.length} of {snapshot.entries.length} configured entries shown.
          {(snapshot.attribution === 'available' || snapshot.attribution === 'partial') && <> {runningMatches} configured {runningMatches === 1 ? 'match' : 'matches'} to running executables.</>}
        </p>
        <p className="action-note">
          {attributionDetail[snapshot.attribution]}
          {(snapshot.attribution === 'available' || snapshot.attribution === 'partial') && <> An executable could also have been opened manually or by another program.</>}
        </p>
        <ul className="process-list">
          {matches.map((entry) => <li className="startup-row" key={entry.id}>
            <div><strong>{entry.name}</strong><div className="quiet">{sourceName[entry.source]}</div></div>
            <div>
              <span>{entryState[entry.state]}</span>
              {entry.evidence === 'running_executable_match' && <div className="quiet">Configured match to a running executable</div>}
            </div>
          </li>)}
        </ul>
      </>}
      {snapshot && <details className="action-note source-coverage">
        <summary>Source coverage</summary>
        <dl className="details">{snapshot.coverage.map((coverage) => <div key={coverage.source}>
          <dt>{sourceName[coverage.source]}</dt>
          <dd>{coverageState[coverage.status]}{coverage.detail && <> · {coverage.detail}</>}</dd>
        </div>)}</dl>
      </details>}
    </section>
  </>;
}
