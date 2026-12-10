import React, { useEffect, useState } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { useI18n } from '../hooks/useI18n';

interface Suggestion { id: string; intent: string; tools: string[]; occurrences: number; success_rate: number; score: number; accepted: boolean; skill_markdown: string }
interface Experience { id: string; success: boolean; tools_used: string[]; feedback: number | null }
interface Snapshot { enabled: boolean; experiences: Experience[]; suggestions: Suggestion[] }
interface Router { enabled: boolean; provider_id: string; model_id: string }
const command = <T,>(request: Record<string, unknown>) => invoke<T>('peripheral_command', { request });
const button = 'btn btn-secondary';

export default function LearningPanel() {
  const { t } = useI18n();
  const [snapshot, setSnapshot] = useState<Snapshot>({ enabled: false, experiences: [], suggestions: [] });
  const [router, setRouter] = useState<Router>({ enabled: false, provider_id: '', model_id: '' });
  const [error, setError] = useState('');
  const [message, setMessage] = useState('');
  const [busy, setBusy] = useState(false);
  const refresh = async () => {
    const [data, config] = await Promise.all([command<Snapshot>({ action: 'learning_status' }), command<Router>({ action: 'performance_status' })]);
    setSnapshot(data); setRouter(config);
  };
  useEffect(() => { refresh().catch(e => setError(String(e))); }, []);
  const run = async (request: Record<string, unknown>, success: string) => {
    setBusy(true); setError(''); setMessage('');
    try { await command(request); await refresh(); setMessage(success); }
    catch (e) { setError(String(e)); } finally { setBusy(false); }
  };
  const download = (suggestion: Suggestion) => {
    const url = URL.createObjectURL(new Blob([suggestion.skill_markdown], { type: 'text/markdown;charset=utf-8' }));
    const link = document.createElement('a'); link.href = url; link.download = 'SKILL.md'; link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  };
  return <section className="space-y-3 text-[13px]">
    <p className="text-deepseek-textSecondary">{t('services.learning.description')}</p>
    <div className="flex flex-wrap gap-2">
      <button className={button} disabled={busy} onClick={() => run({ action: 'learning_configure', enabled: true }, t('services.learning.enabled'))}>{t('services.learning.enable')}</button>
      <button className={button} disabled={busy} onClick={() => run({ action: 'learning_configure', enabled: false }, t('services.learning.disabled'))}>{t('services.learning.disable')}</button>
      <button className={button} disabled={busy} onClick={() => refresh().catch(e => setError(String(e)))}>{t('services.refresh')}</button>
    </div>
    {error && <p role="alert" className="text-red-500">{error}</p>}{message && <p role="status">{message}</p>}
    <p>{t('services.learning.counts', { runs: snapshot.experiences.length, workflows: snapshot.suggestions.length })}</p>
    {snapshot.suggestions.map(s => <article key={s.id} className="space-y-2 rounded-lg border border-deepseek-border p-3">
      <p>{t('services.learning.suggestion', { intent: s.intent, tools: s.tools.join(' → '), count: s.occurrences, rate: Math.round(s.success_rate * 100) })}</p>
      <details><summary>{t('services.learning.previewSkill')}</summary><pre className="whitespace-pre-wrap">{s.skill_markdown}</pre></details>
      <div className="flex flex-wrap gap-2">
        <button className={button} disabled={busy || s.accepted} onClick={() => run({ action: 'learning_accept', id: s.id }, t('services.learning.acceptedMessage'))}>{s.accepted ? t('services.learning.accepted') : t('services.learning.accept')}</button>
        <button className={button} onClick={() => download(s)}>{t('services.learning.download')}</button>
      </div>
    </article>)}
    <details><summary>{t('services.learning.recent')}</summary>{snapshot.experiences.slice(-20).map(e => <div key={e.id} className="my-2 flex flex-wrap items-center gap-2">
      <span>{t('services.learning.run', {
        tools: e.tools_used.join(' → ') || t('services.learning.noTools'),
        result: e.success ? t('services.learning.succeeded') : t('services.learning.failed'),
        feedback: e.feedback ?? t('services.learning.unrated'),
      })}</span>
      <button className={button} disabled={busy} onClick={() => run({ action: 'learning_feedback', id: e.id, rating: 1 }, t('services.learning.feedbackSaved'))}>{t('services.learning.helpful')}</button>
      <button className={button} disabled={busy} onClick={() => run({ action: 'learning_feedback', id: e.id, rating: 0 }, t('services.learning.feedbackSaved'))}>{t('services.learning.notHelpful')}</button>
    </div>)}</details>
    <h4 className="pt-2 font-medium">{t('services.learning.routerTitle')}</h4>
    <p className="text-deepseek-textSecondary">{t('services.learning.routerDescription')}</p>
    <label className="flex items-center gap-2"><input type="checkbox" checked={router.enabled} onChange={e => setRouter({ ...router, enabled: e.target.checked })} />{t('services.learning.routerEnable')}</label>
    <label className="grid gap-1 text-deepseek-textSecondary">{t('services.providerId')}<input className="field-control" value={router.provider_id} onChange={e => setRouter({ ...router, provider_id: e.target.value })} /></label>
    <label className="grid gap-1 text-deepseek-textSecondary">{t('services.modelId')}<input className="field-control" value={router.model_id} onChange={e => setRouter({ ...router, model_id: e.target.value })} /></label>
    <button className="btn btn-primary" disabled={busy} onClick={() => run({ action: 'performance_configure', config: router }, t('services.learning.routerSaved'))}>{t('services.learning.routerSave')}</button>
  </section>;
}
