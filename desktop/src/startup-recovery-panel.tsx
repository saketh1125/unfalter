import { invoke } from '@tauri-apps/api/core';
import { useCallback, useEffect, useState } from 'react';
import type { StartupRecoveryStatus } from './contracts';

const commands = {
  disable: 'disable_startup_entry',
  undo: 'undo_startup_entry',
  reconcile: 'reconcile_startup_entry',
} as const;

type StartupRecoveryAction = keyof typeof commands;

const outcomeMessage = {
  cancelled: 'Startup action canceled.',
  unchanged: 'Windows still reports the original task state.',
  reconciled: 'Unfalter checked the task and updated the recovery record.',
  no_pending: 'There is no pending recovery to check.',
};

const verifiedMessage: Record<StartupRecoveryAction, string> = {
  disable: 'Windows reports the lab task disabled.',
  undo: 'Windows reports the lab task restored.',
  reconcile: 'Unfalter verified the task state and updated the recovery record.',
};

const taskState: Record<StartupRecoveryStatus['state'], string> = {
  enabled: 'Enabled',
  disabled: 'Disabled',
  unavailable: 'Unavailable',
};

type StartupRecoveryOutcome = keyof typeof outcomeMessage | 'verified' | 'manual_recovery';

export function StartupRecoveryPanel({ refreshInventory }: { refreshInventory: () => Promise<void> }) {
  const [recovery, setRecovery] = useState<StartupRecoveryStatus | null>(null);
  const [reading, setReading] = useState(true);
  const [acting, setActing] = useState(false);
  const [status, setStatus] = useState('');
  const [readError, setReadError] = useState('');
  const [actionError, setActionError] = useState('');

  const refresh = useCallback(async () => {
    setReading(true);
    try {
      setRecovery(await invoke<StartupRecoveryStatus | null>('read_startup_recovery'));
      setReadError('');
    } catch (failure) {
      setRecovery(null);
      setReadError(typeof failure === 'string' ? failure : 'Unable to read startup recovery status.');
    } finally {
      setReading(false);
    }
  }, []);

  useEffect(() => { void refresh(); }, [refresh]);

  async function act(action: StartupRecoveryAction, operationId?: string) {
    setActing(true);
    setStatus('');
    setActionError('');
    try {
      const result = await invoke<StartupRecoveryOutcome>(commands[action], operationId ? { operationId } : undefined);
      if (result === 'manual_recovery') {
        setActionError('Unfalter could not verify the lab task state. Manual recovery is required.');
      } else {
        setStatus(result === 'verified' ? verifiedMessage[action] : outcomeMessage[result]);
      }
    } catch (failure) {
      setActionError(typeof failure === 'string' ? failure : 'The startup recovery action could not complete.');
    } finally {
      await Promise.all([refresh(), refreshInventory()]);
      setActing(false);
    }
  }

  if (!recovery && !readError && !actionError) return null;

  const busy = reading || acting;
  const undoId = recovery?.undo_id;

  return (
    <section className="panel" aria-labelledby="startup-recovery-title">
      <header className="panel-header action-header">
        <div>
          <h2 id="startup-recovery-title">Startup recovery lab</h2>
          <p>Test reversible sign-in changes on the lab’s Windows scheduled task.</p>
        </div>
        <button className="button" disabled={busy} onClick={() => void refresh()}>{reading ? 'Reading…' : 'Refresh task'}</button>
      </header>
      {status && <p className="action-note" role="status">{status}</p>}
      {readError && <p className="action-note" role="alert">{readError}</p>}
      {actionError && <p className="action-note" role="alert">{actionError}</p>}
      {recovery && <>
        <div className="startup-row">
          <code>{recovery.task_path}</code>
          <strong>{taskState[recovery.state]}</strong>
        </div>
        {recovery.needs_reconcile ? <div className="action-footer">
          <p>Check the pending recovery record before changing the task again.</p>
          <button className="button" disabled={busy} onClick={() => void act('reconcile')}>Check pending recovery</button>
        </div> : recovery.state === 'enabled' ? <div className="action-footer">
          <p>Disabling the task prevents it from running at sign-in.</p>
          <button className="button" disabled={busy} onClick={() => void act('disable')}>Disable task</button>
        </div> : recovery.state === 'disabled' && undoId ? <div className="action-footer">
          <p>Undo restores the task using the latest verified recovery record.</p>
          <button className="button" disabled={busy} onClick={() => void act('undo', undoId)}>Undo disable</button>
        </div> : recovery.state === 'unavailable' ? <p className="action-note">The reviewed lab task is missing or did not pass the safety checks.</p> :
          <p className="action-note">Undo is available after Unfalter verifies a disable and the task still matches that recovery record.</p>}
      </>}
    </section>
  );
}
