import { invoke } from '@tauri-apps/api/core';
import { useCallback, useEffect, useState } from 'react';
import type { CleanupOutcome, CleanupPreview, ProcessEntry, ProcessSnapshot } from './contracts';
import { CleanupAdvicePanel } from './cleanup-advice-panel';
import { formatBytes } from './display';

type CleanupScan = { id: number; preview: CleanupPreview };
const integer = new Intl.NumberFormat();
const pageSize = 60;

function message(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

export function CleanupPanel({ onCleaned }: { onCleaned: () => void }) {
  const [scan, setScan] = useState<CleanupScan>();
  const [selection, setSelection] = useState<string[]>([]);
  const [pending, setPending] = useState<'scan' | 'clean'>();
  const [status, setStatus] = useState('');
  const [error, setError] = useState('');
  const [recoveryPaths, setRecoveryPaths] = useState<string[]>([]);
  const groups = (scan?.preview.groups ?? []).filter((group) => group.observed_files > 0)
    .sort((left, right) => right.observed_bytes - left.observed_bytes);
  const available = groups.filter((group) => group.files > 0);
  const allSelected = available.length > 0 && selection.length === available.length;
  const selectedBytes = available.reduce((total, group) => selection.includes(group.id) ? total + group.bytes : total, 0);
  const totalBytes = available.reduce((total, group) => total + group.bytes, 0);
  const observedBytes = groups.reduce((total, group) => total + group.observed_bytes, 0);

  async function scanFiles() {
    setPending('scan');
    setScan(undefined);
    setSelection([]);
    setStatus('');
    setError('');
    try {
      const result = await invoke<CleanupScan>('scan_storage_cleanup');
      setScan(result);
      setRecoveryPaths((previous) => [...new Set([...previous, ...result.preview.recovery_paths])]);
    } catch (failure) {
      setError(message(failure, 'Unfalter could not scan the temporary files and caches.'));
    } finally {
      setPending(undefined);
    }
  }

  async function cleanFiles() {
    if (!scan || selection.length === 0) return;
    setPending('clean');
    setError('');
    setStatus('');
    try {
      const result = await invoke<CleanupOutcome | null>('clean_storage', { scanId: scan.id, groups: selection });
      if (!result) {
        setStatus('Cleanup canceled.');
        return;
      }
      setScan(undefined);
      setSelection([]);
      setRecoveryPaths((previous) => [...new Set([...previous, ...result.recovery_paths])]);
      const skipped = result.files_skipped > 0 ? ` ${integer.format(result.files_skipped)} skipped.` : '';
      const before = result.system_free_before_bytes;
      const after = result.system_free_after_bytes;
      const freeSpace = before != null && after != null
        ? ` System drive free space went from ${formatBytes(before)} to ${formatBytes(after)} (${after < before ? '−' : '+'}${formatBytes(Math.abs(after - before))} observed).` : '';
      setStatus(`Removed ${integer.format(result.files_removed)} files totaling ${formatBytes(result.bytes_removed)}.${skipped}${freeSpace}`);
      if (result.files_removed > 0) onCleaned();
    } catch (failure) {
      setError(message(failure, 'Unfalter could not clean the selected files. Scan again.'));
    } finally {
      setPending(undefined);
    }
  }

  function toggle(id: string) {
    setSelection((previous) => previous.includes(id) ? previous.filter((item) => item !== id) : [...previous, id]);
  }

  return (
    <section className="panel" aria-labelledby="cleanup-title">
      <header className="panel-header action-header">
        <div><h2 id="cleanup-title">Free up storage</h2><p>Review temporary files and known app caches, then choose what to delete.</p></div>
        <button className="button" disabled={!!pending} onClick={() => void scanFiles()}>{pending === 'scan' ? 'Scanning…' : scan ? 'Scan again' : 'Scan for cleanup'}</button>
      </header>
      {scan && <>
        <div className="action-totals">
          <span><strong>{formatBytes(observedBytes)}</strong> scanned · <strong>{formatBytes(totalBytes)}</strong> eligible</span>
          {available.length > 0 && <button className="button" disabled={!!pending} onClick={() => setSelection(allSelected ? [] : available.map((group) => group.id))}>{allSelected ? 'Clear selection' : 'Select all'}</button>}
        </div>
        <ul className="cleanup-list">
          {groups.map((group) => (
            <li key={group.id}>
              <label className="cleanup-row">
                <input type="checkbox" checked={selection.includes(group.id)} disabled={!!pending || group.files === 0} onChange={() => toggle(group.id)} />
                <span><strong>{group.label}</strong><small>{group.description}</small></span>
                <span className="cleanup-size"><strong>{formatBytes(group.observed_bytes)} scanned</strong><small>{formatBytes(group.bytes)} eligible · {integer.format(group.files)} of {integer.format(group.observed_files)} files</small></span>
              </label>
            </li>
          ))}
        </ul>
        {scan.preview.truncated && <p className="action-note">This scan reached its limit. Its totals cover the files included in this scan.</p>}
        {available.length === 0 && <p className="action-note">No eligible files were found in the supported locations.</p>}
        <div className="action-footer">
          <button className="button primary" disabled={!!pending || selection.length === 0} onClick={() => void cleanFiles()}>{pending === 'clean' ? 'Cleaning…' : `Clean selected (${formatBytes(selectedBytes)})`}</button>
          <p>Close related apps first. Cleanup permanently deletes eligible files that are at least 24 hours old.</p>
        </div>
      </>}
      <CleanupAdvicePanel scanId={scan?.id} groups={available} disabled={!!pending} />
      {status && <p className="action-note" role="status">{status}</p>}
      {error && <p className="action-note" role="alert">{error}</p>}
      {recoveryPaths.length > 0 && (
        <details className="action-note recovery-paths" open>
          <summary>Cleanup recovery folders</summary>
          <p>Check these folders for files that could not be returned to their original location. Any retained files keep their original filenames.</p>
          <ul>{recoveryPaths.map((path) => <li key={path}><code>{path}</code></li>)}</ul>
        </details>
      )}
    </section>
  );
}

export function ProcessPanel({ onStopped, memorySummary }: { onStopped: () => void; memorySummary?: string }) {
  const [snapshot, setSnapshot] = useState<ProcessSnapshot>();
  const [pending, setPending] = useState(true);
  const [acting, setActing] = useState(false);
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState('all');
  const [limit, setLimit] = useState(pageSize);
  const [status, setStatus] = useState('');
  const [error, setError] = useState('');

  const refresh = useCallback(async () => {
    setPending(true);
    setError('');
    try {
      setSnapshot(await invoke<ProcessSnapshot>('read_processes'));
    } catch (failure) {
      setError(message(failure, 'Unfalter could not read the process list.'));
    } finally {
      setPending(false);
    }
  }, []);

  useEffect(() => { void refresh(); }, [refresh]);

  async function stop(process: ProcessEntry) {
    setActing(true);
    setStatus('');
    setError('');
    try {
      const requested = await invoke<boolean>('end_process', { pid: process.pid, identity: process.identity });
      if (requested) {
        setStatus(`Stop requested for ${process.name} (PID ${process.pid}).`);
        await refresh();
        onStopped();
      } else {
        setStatus('Process action canceled.');
      }
    } catch (failure) {
      setError(message(failure, 'Unfalter could not stop the selected process.'));
    } finally {
      setActing(false);
    }
  }

  const search = query.trim().toLowerCase();
  const processes = snapshot?.processes ?? [];
  const matching = processes.filter((process) => {
    if (filter === 'review' && !process.review) return false;
    if (filter === 'stoppable' && !process.can_stop) return false;
    return !search || `${process.name} ${process.pid} ${process.path ?? ''}`.toLowerCase().includes(search);
  });

  return (
    <section className="panel" aria-labelledby="process-title">
      <header className="panel-header action-header">
        <div><h2 id="process-title">Free up RAM</h2><p>{memorySummary ?? 'Find apps using memory and end eligible processes you no longer need.'}</p></div>
        <button className="button" disabled={pending || acting} onClick={() => void refresh()}>{pending ? 'Reading…' : 'Refresh processes'}</button>
      </header>
      <div className="process-filters">
        <label>Search<input type="search" value={query} placeholder="App, PID, or path" onChange={(event) => { setQuery(event.target.value); setLimit(pageSize); }} /></label>
        <label>Show<select value={filter} onChange={(event) => { setFilter(event.target.value); setLimit(pageSize); }}>
          <option value="all">All processes</option><option value="review">Review flags</option><option value="stoppable">Can end</option>
        </select></label>
      </div>
      <p className="action-note">Memory is the amount currently resident in RAM and can include shared pages. Review flags are clues for investigating a process.</p>
      {status && <p className="action-note" role="status">{status}</p>}
      {error && <p className="action-note" role="alert">{error}</p>}
      {matching.length > 0 ? <>
        <ul className="process-list">
          {matching.slice(0, limit).map((process) => (
            <li key={`${process.pid}:${process.identity}`} className="process-row">
              <div className="process-info">
                <strong>{process.name}</strong>
                <span className="quiet">PID {process.pid}</span>
                {process.review && <p className="process-review">{process.review}</p>}
                {(process.path || process.parent_pid != null) && <details>
                  <summary>Process details</summary>
                  {process.path && <code>{process.path}</code>}
                  {process.parent_pid != null && <p>Parent PID {process.parent_pid}</p>}
                </details>}
              </div>
              <strong className="process-memory">{formatBytes(process.memory_bytes)}</strong>
              {process.can_stop
                ? <button className="button" disabled={acting || pending} onClick={() => void stop(process)} aria-label={`End ${process.name} (PID ${process.pid})`}>End process</button>
                : <span className="quiet process-protected">View only</span>}
            </li>
          ))}
        </ul>
        <div className="action-footer">
          <p>Showing {integer.format(Math.min(limit, matching.length))} of {integer.format(matching.length)} processes</p>
          {limit < matching.length && <button className="button" onClick={() => setLimit(limit + pageSize)}>Show more</button>}
        </div>
      </> : !pending && !error && <p className="action-note">No processes matched this view.</p>}
    </section>
  );
}
