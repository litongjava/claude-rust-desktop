import { useCallback, useEffect, useState } from 'react';
import { Brain, Search, Database, Trash2, Settings, RefreshCw, Clock, Star, X, Plus, Pencil } from 'lucide-react';
import { memoryApi, type MemoryConfig, type MemoryItem, type MemoryStats } from '../api/memory';
import DreamControls from './DreamControls';
import { useI18n } from '../hooks/useI18n';

const inputClass = 'w-full rounded-lg border border-deepseek-border bg-deepseek-bg px-3 py-2 text-sm text-deepseek-text';
const buttonClass = 'rounded-lg bg-deepseek-accent px-4 py-2 text-sm text-white disabled:opacity-50';

export function MemoryPanel() {
  const { t } = useI18n();
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<MemoryItem[]>([]);
  const [stats, setStats] = useState<MemoryStats | null>(null);
  const [config, setConfig] = useState<MemoryConfig | null>(null);
  const [draftConfig, setDraftConfig] = useState<MemoryConfig | null>(null);
  const [showConfig, setShowConfig] = useState(false);
  const [showAdd, setShowAdd] = useState(false);
  const [showDream, setShowDream] = useState(false);
  const [content, setContent] = useState('');
  const [importance, setImportance] = useState(0.7);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [searchedQuery, setSearchedQuery] = useState('');
  const [archiveText, setArchiveText] = useState('');
  const [previewed, setPreviewed] = useState(false);
  const [editing, setEditing] = useState<{ id: string; content: string; importance: number } | null>(null);

  const refresh = useCallback(async (search = '') => {
    const [nextStats, nextConfig, items] = await Promise.all([memoryApi.stats(), memoryApi.config(), memoryApi.search(search)]);
    setStats(nextStats);
    setConfig(nextConfig);
    setResults(items);
    setSearchedQuery(search);
  }, []);

  useEffect(() => {
    setBusy(true);
    refresh().catch(e => setError(String(e.message || e))).finally(() => setBusy(false));
  }, [refresh]);

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError('');
    setNotice('');
    try { await action(); } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };

  const saveMemory = () => run(async () => {
    await memoryApi.ingest(content.trim(), importance);
    setContent('');
    setShowAdd(false);
    await refresh(query);
    setNotice(t('memoryPanel.saved'));
  });

  const saveConfig = () => run(async () => {
    if (!draftConfig) return;
    await memoryApi.saveConfig(draftConfig);
    setShowConfig(false);
    await refresh(query);
    setNotice(t('memoryPanel.settingsSaved'));
  });

  const saveEdit = () => run(async () => {
    if (!editing) return;
    await memoryApi.update(editing.id, editing.content.trim(), editing.importance);
    setEditing(null);
    await refresh(query);
    setNotice(t('memoryPanel.updated'));
  });

  const removeItem = (item: MemoryItem) => {
    if (!window.confirm(t('memoryPanel.confirmDelete'))) return;
    void run(async () => { await memoryApi.remove(item.id); await refresh(query); setNotice(t('memoryPanel.deleted')); });
  };

  const clear = () => {
    if (!window.confirm(t('memoryPanel.confirmClear'))) return;
    void run(async () => { await memoryApi.clear(); await refresh(query); setNotice(t('memoryPanel.cleared')); });
  };

  return (
    <div className="flex h-full flex-col bg-deepseek-bg text-deepseek-text">
      <div className="flex items-center justify-between border-b border-deepseek-border px-4 py-3">
        <h2 className="flex items-center gap-2 text-sm font-semibold"><Brain size={20} />{t('memoryPanel.title')}</h2>
        <div className="flex gap-2">
          <button aria-label={t('memoryPanel.refresh')} title={t('memoryPanel.refresh')} disabled={busy} onClick={() => void run(() => refresh(query))} className="rounded p-2 hover:bg-deepseek-hover"><RefreshCw size={16} className={busy ? 'animate-spin' : ''} /></button>
          <button aria-label={t('memoryPanel.settings')} title={t('memoryPanel.settings')} disabled={!config || busy} onClick={() => { setDraftConfig(config && { ...config }); setShowConfig(true); }} className="rounded p-2 hover:bg-deepseek-hover"><Settings size={16} /></button>
          <button aria-label={t('memoryPanel.clear')} title={t('memoryPanel.clear')} disabled={busy || !stats?.total_memories} onClick={clear} className="rounded p-2 text-red-500 hover:bg-red-500/10 disabled:opacity-40"><Trash2 size={16} /></button>
        </div>
      </div>
      <div className="flex-1 space-y-4 overflow-y-auto p-4">
        <p className="text-xs leading-5 text-deepseek-textSecondary">{t('memoryPanel.intro')}</p>
        {error && <div role="alert" className="rounded-lg bg-red-500/10 p-3 text-sm text-red-500">{error}</div>}
        {notice && <div role="status" className="rounded-lg bg-green-500/10 p-3 text-sm text-green-600">{notice}</div>}
        {config && !config.enabled && <p className="rounded-lg bg-deepseek-hover p-3 text-sm">{t('memoryPanel.disabled')}</p>}
        {stats && <div className="flex flex-wrap items-center gap-3 rounded-lg border border-deepseek-border p-3 text-xs text-deepseek-textSecondary">
          <span className="flex items-center gap-1"><Database size={14} />{t('memoryPanel.count', { n: stats.total_memories.toLocaleString() })}</span>
          <span>{t('memoryPanel.tokens', { n: stats.total_tokens_approx.toLocaleString() })}</span>
          <span>{stats.backend}</span>
        </div>}
        <form onSubmit={e => { e.preventDefault(); void run(() => refresh(query)); }} className="flex gap-2">
          <input aria-label={t('memoryPanel.searchAria')} value={query} onChange={e => setQuery(e.target.value)} placeholder={t('memoryPanel.searchPlaceholder')} className={inputClass} />
          <button aria-label={t('memoryPanel.search')} disabled={busy || !config?.enabled} className={buttonClass}><Search size={16} /></button>
        </form>
        <details className="space-y-3 rounded-lg border border-deepseek-border p-3">
          <summary>{t('memoryPanel.importExport')}</summary>
          <p className="text-xs text-deepseek-textSecondary">{t('memoryPanel.importHelp')}</p>
          <button className={buttonClass} disabled={busy} onClick={() => void run(async () => {
            const archive = await memoryApi.exportArchive();
            const url = URL.createObjectURL(new Blob([JSON.stringify(archive, null, 2)], { type: 'application/json' }));
            const link = document.createElement('a'); link.href = url; link.download = 'personal-memory.json'; link.click();
            setTimeout(() => URL.revokeObjectURL(url), 1000);
            setNotice(t('memoryPanel.exported', { n: archive.memories.length }));
          })}>{t('memoryPanel.export')}</button>
          <textarea aria-label={t('memoryPanel.importAria')} rows={5} className={inputClass} value={archiveText} onChange={e => { setArchiveText(e.target.value); setPreviewed(false); }} placeholder={t('memoryPanel.importPlaceholder')} />
          <div className="flex gap-2">
            <button className={buttonClass} disabled={busy || !archiveText.trim()} onClick={() => void run(async () => {
              setPreviewed(false);
              const report = await memoryApi.importArchive(JSON.parse(archiveText), true);
              setPreviewed(true); setNotice(t('memoryPanel.previewReport', { imported: report.imported, skipped: report.skipped }));
            })}>{t('memoryPanel.preview')}</button>
            <button className={buttonClass} disabled={busy || !previewed} onClick={() => void run(async () => {
              const report = await memoryApi.importArchive(JSON.parse(archiveText), false);
              setPreviewed(false); await refresh(query);
              setNotice(t('memoryPanel.importReport', { imported: report.imported, skipped: report.skipped, backup: report.backup ?? '' }));
            })}>{t('memoryPanel.confirmImport')}</button>
          </div>
        </details>
        <button onClick={() => setShowAdd(!showAdd)} disabled={busy || !config?.enabled} className="flex items-center gap-1 text-sm text-deepseek-primary disabled:opacity-40"><Plus size={16} />{t('memoryPanel.add')}</button>
        <button className="text-sm text-deepseek-primary" onClick={() => setShowDream(!showDream)}>{t('memoryPanel.dream')}</button>
        {showDream && <DreamControls onComplete={() => { void refresh(query).catch(e => setError(String(e))); }} />}
        {showAdd && <form onSubmit={e => { e.preventDefault(); void saveMemory(); }} className="space-y-3 rounded-lg border border-deepseek-border p-3">
          <textarea aria-label={t('memoryPanel.content')} maxLength={32000} required rows={4} value={content} onChange={e => setContent(e.target.value)} placeholder={t('memoryPanel.contentPlaceholder')} className={inputClass} />
          <label className="flex items-center gap-3 text-xs">{t('memoryPanel.importanceValue', { value: importance.toFixed(1) })}<input aria-label={t('memoryPanel.importance')} type="range" min={config?.min_importance_threshold ?? 0} max="1" step="0.1" value={importance} onChange={e => setImportance(Number(e.target.value))} /></label>
          <button disabled={busy || !content.trim() || importance < (config?.min_importance_threshold ?? 0)} className={buttonClass}>{t('memoryPanel.save')}</button>
        </form>}
        <div className="space-y-3">
          {results.map(item => <article key={item.id} className="rounded-lg border border-deepseek-border bg-deepseek-surface p-3">
            <div className="mb-2 flex flex-wrap items-center gap-3 text-xs text-deepseek-textSecondary">
              <span className="flex items-center gap-1"><Star size={12} />{item.importance.toFixed(2)}</span>
              <span className="flex items-center gap-1"><Clock size={12} />{new Date(item.created_at).toLocaleString()}</span>
              {item.similarity_score != null && <span>{t('memoryPanel.match', { n: (item.similarity_score * 100).toFixed(0) })}</span>}
              <span>{item.metadata?.type === 'manual' ? t('memoryPanel.manual') : t('memoryPanel.fromConversation')}</span>
              <span className="ml-auto flex gap-1">
                <button aria-label={t('memoryPanel.editAria')} title={t('memoryPanel.edit')} disabled={busy} onClick={() => setEditing({ id: item.id, content: item.content, importance: item.importance })} className="rounded p-1 hover:bg-deepseek-hover"><Pencil size={14} /></button>
                <button aria-label={t('memoryPanel.deleteAria')} title={t('memoryPanel.delete')} disabled={busy} onClick={() => removeItem(item)} className="rounded p-1 text-red-500 hover:bg-deepseek-hover"><Trash2 size={14} /></button>
              </span>
            </div>
            {editing?.id === item.id ? <form onSubmit={e => { e.preventDefault(); void saveEdit(); }} className="space-y-3">
              <textarea aria-label={t('memoryPanel.editContent')} maxLength={32000} required rows={4} value={editing.content} onChange={e => setEditing({ ...editing, content: e.target.value })} className={inputClass} />
              <label className="flex items-center gap-3 text-xs">{t('memoryPanel.importanceValue', { value: editing.importance.toFixed(1) })}<input aria-label={t('memoryPanel.editImportance')} type="range" min={0} max={1} step={0.1} value={editing.importance} onChange={e => setEditing({ ...editing, importance: Number(e.target.value) })} /></label>
              <div className="flex gap-2">
                <button disabled={busy || !editing.content.trim()} className={buttonClass}>{t('memoryPanel.saveChanges')}</button>
                <button type="button" onClick={() => setEditing(null)} className="rounded-lg border border-deepseek-border px-4 py-2 text-sm">{t('memoryPanel.cancel')}</button>
              </div>
            </form> : <p className="whitespace-pre-wrap break-words text-sm">{item.content}</p>}
          </article>)}
          {!busy && config?.enabled && results.length === 0 && <p className="py-8 text-center text-sm text-deepseek-textSecondary">{searchedQuery ? t('memoryPanel.noMatch') : t('memoryPanel.empty')}</p>}
        </div>
      </div>
      {showConfig && draftConfig && <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4" onClick={() => setShowConfig(false)}>
        <div role="dialog" aria-modal="true" aria-label={t('memoryPanel.settingsTitle')} className="w-full max-w-md space-y-4 rounded-xl border border-deepseek-border bg-deepseek-bg p-5 shadow-xl" onClick={e => e.stopPropagation()}>
          <div className="flex items-center justify-between"><h3 className="font-semibold">{t('memoryPanel.settingsTitle')}</h3><button aria-label={t('memoryPanel.closeSettings')} onClick={() => setShowConfig(false)}><X size={18} /></button></div>
          <label className="flex items-center justify-between text-sm">{t('memoryPanel.enable')}<input type="checkbox" checked={draftConfig.enabled} onChange={e => setDraftConfig({ ...draftConfig, enabled: e.target.checked })} /></label>
          <label className="block space-y-1 text-sm"><span>{t('memoryPanel.defaultLimit')}</span><input type="number" min="1" max="50" value={draftConfig.search_top_k} onChange={e => setDraftConfig({ ...draftConfig, search_top_k: Number(e.target.value) })} className={inputClass} /></label>
          <label className="block space-y-1 text-sm"><span>{t('memoryPanel.minImportance')}</span><input type="number" min="0" max="1" step="0.1" value={draftConfig.min_importance_threshold} onChange={e => setDraftConfig({ ...draftConfig, min_importance_threshold: Number(e.target.value) })} className={inputClass} /></label>
          {error && <p role="alert" className="text-sm text-red-500">{error}</p>}
          <button disabled={busy || draftConfig.search_top_k < 1 || draftConfig.search_top_k > 50 || !Number.isInteger(draftConfig.search_top_k) || draftConfig.min_importance_threshold < 0 || draftConfig.min_importance_threshold > 1} onClick={() => void saveConfig()} className={buttonClass}>{t('memoryPanel.saveSettings')}</button>
        </div>
      </div>}
    </div>
  );
}

export default MemoryPanel;
