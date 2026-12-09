import { useEffect, useRef, useState } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { startVisiblePolling } from '../hooks/useVisiblePolling';
import { useI18n } from '../hooks/useI18n';

interface Config { enabled: boolean; provider: string; model: string; min_hours: number; min_memories: number }
interface Snapshot {
  config: Config;
  memory: { pending: number; last_run: string | null; runs: number };
  services: { name: string; state: string; error: string | null }[];
}
const command = <T,>(request: Record<string, unknown>) => invoke<T>('peripheral_command', { request });
const buttonClass = 'btn btn-secondary';

export default function DreamControls({ onComplete }: { onComplete: () => void }) {
  const { t } = useI18n();
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [config, setConfig] = useState<Config>({ enabled: false, provider: '', model: '', min_hours: 24, min_memories: 5 });
  const [dirty, setDirty] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const completion = useRef(onComplete); completion.current = onComplete;
  useEffect(() => {
    let active = true;
    let runs: number | undefined;
    let initialized = false;
    const refresh = async () => {
      try {
        const next = await command<Snapshot>({ action: 'dream_status' });
        if (!active) return;
        setSnapshot(next);
        if (!initialized) { setConfig(next.config); initialized = true; }
        if (runs !== undefined && next.memory.runs > runs) completion.current();
        runs = next.memory.runs;
      } catch (failure) { if (active) setError(String(failure)); }
    };
    const stop = startVisiblePolling(refresh, 1500);
    return () => { active = false; stop(); };
  }, []);
  const run = async (request: Record<string, unknown>, message: string) => {
    setBusy(true); setError(''); setNotice('');
    try {
      await command(request);
      if (request.action === 'dream_config') setDirty(false);
      setSnapshot(await command<Snapshot>({ action: 'dream_status' }));
      setNotice(message);
    } catch (failure) { setError(String(failure)); }
    finally { setBusy(false); }
  };
  const edit = (update: Partial<Config>) => { setConfig({ ...config, ...update }); setDirty(true); };
  const running = (name: string) => snapshot?.services.some(s => s.name === name && ['running', 'stopping'].includes(s.state));
  const invalid = !config.provider || !config.model || !Number.isInteger(config.min_hours) || config.min_hours < 0 || config.min_hours > 8760 || !Number.isInteger(config.min_memories) || config.min_memories < 1 || config.min_memories > 100;
  return <section className="space-y-3 rounded-xl border border-deepseek-border p-4">
    <h3 className="text-[14px] font-medium">{t('dream.title')}</h3>
    <p className="text-xs text-deepseek-textSecondary">{t('dream.intro')}</p>
    {error && <p role="alert">{error}</p>}{notice && <p role={t('dream.status')}>{notice}</p>}
    {snapshot && <p className="text-xs">{t('dream.status', { pending: snapshot.memory.pending, runs: snapshot.memory.runs, last: snapshot.memory.last_run || t('dream.never') })}</p>}
    <label className="grid gap-1 text-[13px] text-deepseek-textSecondary sm:grid-cols-[12rem_1fr] sm:items-center">{t('dream.provider')}<input aria-label={t('dream.provider')} className="field-control" value={config.provider} onChange={e => edit({ provider: e.target.value })} /></label>
    <label className="grid gap-1 text-[13px] text-deepseek-textSecondary sm:grid-cols-[12rem_1fr] sm:items-center">{t('dream.model')}<input aria-label={t('dream.model')} className="field-control" value={config.model} onChange={e => edit({ model: e.target.value })} /></label>
    <label className="grid gap-1 text-[13px] text-deepseek-textSecondary sm:grid-cols-[12rem_1fr] sm:items-center">{t('dream.minHours')}<input aria-label={t('dream.minHoursAria')} type="number" min="0" max="8760" value={config.min_hours} onChange={e => edit({ min_hours: Number(e.target.value) })} className="field-control w-28" /></label>
    <label className="grid gap-1 text-[13px] text-deepseek-textSecondary sm:grid-cols-[12rem_1fr] sm:items-center">{t('dream.minMemories')}<input aria-label={t('dream.minMemoriesAria')} type="number" min="1" max="100" value={config.min_memories} onChange={e => edit({ min_memories: Number(e.target.value) })} className="field-control w-28" /></label>
    <label className="flex items-center gap-2 text-[13px]"><input type="checkbox" checked={config.enabled} onChange={e => edit({ enabled: e.target.checked })} />{t('dream.enable')}</label>
    <div className="flex flex-wrap gap-2">
      <button className={buttonClass} disabled={busy || invalid} onClick={() => void run({ action: 'dream_config', config }, t('dream.saved'))}>{t('dream.save')}</button>
      <button className={buttonClass} disabled={busy || dirty || invalid || !snapshot || running('memory-dream')} onClick={() => void run({ action: 'dream_start', automatic: false }, t('dream.started'))}>{t('dream.runNow')}</button>
      <button className={buttonClass} disabled={busy || !running('memory-dream')} onClick={() => void run({ action: 'dream_stop', automatic: false }, t('dream.stopped'))}>{t('dream.cancel')}</button>
      <button className={buttonClass} disabled={busy || dirty || invalid || !config.enabled || !snapshot || running('auto-dream')} onClick={() => void run({ action: 'dream_start', automatic: true }, t('dream.autoStarted'))}>{t('dream.startAuto')}</button>
      <button className={buttonClass} disabled={busy || !running('auto-dream')} onClick={() => void run({ action: 'dream_stop', automatic: true }, t('dream.autoStopped'))}>{t('dream.stopAuto')}</button>
    </div>
    {snapshot?.services.filter(s => ['auto-dream', 'memory-dream'].includes(s.name)).map(s => <p key={s.name} className="text-xs">{s.name}：{s.state}{s.error && <span role="alert"> — {s.error}</span>}</p>)}
  </section>;
}
