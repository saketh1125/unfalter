import { invoke } from '@tauri-apps/api/core';
import { useState } from 'react';
import type { CleanupGroup } from './contracts';

const providers = {
  open_ai: { name: 'OpenAI-compatible', base: 'https://api.openai.com/v1' },
  anthropic: { name: 'Anthropic Messages', base: 'https://api.anthropic.com/v1' },
  gemini: { name: 'Gemini API', base: 'https://generativelanguage.googleapis.com/v1beta' },
} as const;
type Protocol = keyof typeof providers;
type Advice = { id: string; reason: string };

export function CleanupAdvicePanel({ scanId, groups, disabled }: { scanId?: number; groups: CleanupGroup[]; disabled: boolean }) {
  const [protocol, setProtocol] = useState<Protocol>('open_ai');
  const [baseUrl, setBaseUrl] = useState(providers.open_ai.base as string);
  const [model, setModel] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const [response, setResponse] = useState<{ scanId: number; advice: Advice[] }>();
  const advice = response?.scanId === scanId ? response?.advice : undefined;

  async function analyze() {
    if (scanId == null || !groups.length) return;
    setResponse(undefined);
    setError('');
    setPending(true);
    try {
      const advice = await invoke<Advice[]>('analyze_cleanup', {
        scanId,
        provider: { protocol, base_url: baseUrl, model, api_key: apiKey },
      });
      setResponse({ scanId, advice });
    } catch (failure) {
      setError(typeof failure === 'string' ? failure : 'The cleanup advice request failed.');
    } finally {
      setPending(false);
    }
  }

  return <details className="action-note cleanup-advice">
    <summary>AI cleanup advice</summary>
    <p>Send the eligible category names, file counts, and size totals to your chosen endpoint. Folder scans stay local. The key is held in memory for this view and authenticates the request.</p>
    <form className="advice-fields" onSubmit={(event) => { event.preventDefault(); void analyze(); }}>
      <label>API format<select value={protocol} disabled={pending} onChange={(event) => {
        const next = event.target.value as Protocol;
        setProtocol(next);
        setBaseUrl(providers[next].base);
        setApiKey('');
        setResponse(undefined);
        setError('');
      }}>{Object.entries(providers).map(([value, provider]) => <option key={value} value={value}>{provider.name}</option>)}</select></label>
      <label>API base URL<input type="url" required maxLength={1024} value={baseUrl} onChange={(event) => {
        setBaseUrl(event.target.value);
        setResponse(undefined);
        setApiKey('');
      }} autoComplete="off" spellCheck={false} disabled={pending} /></label>
      <label>Model ID<input required maxLength={200} value={model} onChange={(event) => setModel(event.target.value)} autoComplete="off" spellCheck={false} disabled={pending} /></label>
      <label>API key<input type="password" value={apiKey} maxLength={4096} onChange={(event) => setApiKey(event.target.value)} autoComplete="off" spellCheck={false} disabled={pending} /></label>
      <div className="toolbar"><button className="button" disabled={disabled || pending || scanId == null || !groups.length} type="submit">{pending ? 'Asking provider…' : 'Analyze cleanup options'}</button>
        {apiKey && <button className="button" disabled={pending} type="button" onClick={() => setApiKey('')}>Clear key</button>}</div>
    </form>
    {scanId == null && <p>Run a cleanup scan to get advice.</p>}
    {error && <p role="alert">{error}</p>}
    {advice && (advice.length > 0 ? <ul className="ai-advice-results">{advice.map((item) => <li key={item.id}>
      <strong>{groups.find((group) => group.id === item.id)?.label}</strong><p>{item.reason}</p>
    </li>)}</ul> : <p role="status">The model returned no advice for the eligible categories.</p>)}
  </details>;
}
