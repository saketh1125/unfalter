import { invoke } from '@tauri-apps/api/core';
import { useState } from 'react';
import type { FolderUsage } from './contracts';
import { formatBytes } from './display';

const count = new Intl.NumberFormat();

export function FolderUsagePanel() {
  const [usage, setUsage] = useState<FolderUsage>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');

  async function scan(pickFolder: boolean) {
    setPending(true);
    setError('');
    try {
      const result = await invoke<FolderUsage | null>('read_folder_usage', { pickFolder });
      if (result) setUsage(result);
    } catch (failure) {
      setError(typeof failure === 'string' ? failure : 'The folder scan did not finish.');
    } finally {
      setPending(false);
    }
  }

  return <section className="panel" aria-labelledby="folder-usage-title">
    <header className="panel-header action-header">
      <div><h2 id="folder-usage-title">Folder usage</h2><p>Find the largest items in a folder. Scan again to see what grew or shrank.</p></div>
      <div className="toolbar">
        <button className="button" disabled={pending} onClick={() => void scan(true)}>{pending ? 'Scanning…' : 'Choose folder'}</button>
        {usage && <button className="button" disabled={pending} onClick={() => void scan(false)}>Scan again</button>}
      </div>
    </header>
    {error && <p className="action-note" role="alert">{error}</p>}
    {usage && <>
      <p className="action-note" role="status"><strong>{formatBytes(usage.logical_bytes)}</strong> in {count.format(usage.files)} files · <code>{usage.folder}</code></p>
      {usage.incomplete && <p className="action-note">This scan was incomplete. It reached a scan limit or encountered unreadable entries.</p>}
      <ul className="process-list">{usage.rows.map((row, index) => (
        <li className="startup-row" key={index}>
          <div><strong>{row.name}</strong><div className="quiet">{count.format(row.files)} files</div></div>
          <div>{formatBytes(row.logical_bytes)}{row.bytes_change != null && row.bytes_change !== 0 &&
            <div className="quiet">{row.bytes_change > 0 ? '+' : '−'}{formatBytes(Math.abs(row.bytes_change))}</div>}</div>
        </li>
      ))}</ul>
      {usage.compared && <p className="action-note">Changes are measured against the preceding complete scan of this folder.</p>}
    </>}
  </section>;
}
