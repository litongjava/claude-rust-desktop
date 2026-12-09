import { useEffect, useMemo, useRef, useState } from 'react';
import { fileMemoryApi, type FileMemoryItem, type FileMemoryList } from '../api/fileMemory';
import { useChatStore } from '../stores/useChatStore';
import { useProjectStore } from '../stores/useProjectStore';
import { Pencil, RefreshCw, Search, Trash2 } from 'lucide-react';
import { MemoryPanel } from './MemoryPanel';
import { useI18n } from '../hooks/useI18n';

const template = '---\nname: \ndescription: \nmetadata:\n  type: user\n---\n';
const secondaryButton = 'inline-flex h-9 items-center gap-1.5 rounded-md border border-deepseek-border bg-deepseek-input px-3 text-[13px] font-medium text-deepseek-text transition-colors hover:bg-deepseek-hover disabled:opacity-50';
const iconButton = 'rounded-md p-1.5 text-deepseek-textSecondary transition-colors hover:bg-deepseek-hover hover:text-deepseek-text disabled:opacity-40';
export function FileMemoryPanel() {
  const { t } = useI18n();
  const session = useChatStore(s => s.conversationId);
  const project = useProjectStore(s => s.currentProjectId);
  const scope = useMemo(() => session ? { session_id: session } : project ? { project_id: project } : null, [session, project]);
  const epoch = useRef(0);
  const [legacy, setLegacy] = useState(false);
  const [list, setList] = useState<FileMemoryList | null>(null);
  const [editing, setEditing] = useState<FileMemoryItem | null>(null);
  const [name, setName] = useState('');
  const [content, setContent] = useState(template);
  const [query, setQuery] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    const request = ++epoch.current;
    setList(null); setEditing(null); setName(''); setContent(template); setError('');
    if (!scope || legacy) return;
    setBusy(true);
    fileMemoryApi.list(scope, query).then(value => { if (epoch.current === request) setList(value); })
      .catch(e => { if (epoch.current === request) setError(String(e.message || e)); })
      .finally(() => { if (epoch.current === request) setBusy(false); });
    return () => { ++epoch.current; };
  }, [scope, query, revision, legacy]);
  const mutate = async (action: () => Promise<unknown>) => {
    const request = epoch.current;
    setBusy(true); setError('');
    try { await action(); if (request === epoch.current) setRevision(v => v + 1); }
    catch (e) { if (request === epoch.current) setError(t('memoryPage.conflict', { message: String(e instanceof Error ? e.message : e) })); }
    finally { if (request === epoch.current) setBusy(false); }
  };
  const tab = (active: boolean) => `rounded-md px-3 py-1.5 text-[13px] transition-colors ${active ? 'bg-deepseek-input font-medium text-deepseek-text shadow-xs' : 'text-deepseek-textSecondary hover:text-deepseek-text'}`;
  return <div className="h-full flex-1 overflow-y-auto bg-deepseek-bg">
    <section className="mx-auto max-w-[800px] space-y-5 px-4 py-8 text-deepseek-text md:px-8 md:py-12">
      <header>
        <h1 className="page-title">{t('memoryPage.title')}</h1>
        <p className="page-subtitle mt-1">{t('memoryPage.subtitle')}</p>
      </header>
      <div role="tablist" className="inline-flex gap-0.5 rounded-lg bg-[var(--bg-mode-tabs)] p-[3px]">
        <button role="tab" aria-selected={!legacy} className={tab(!legacy)} onClick={() => setLegacy(false)}>{t('memoryPage.projectTab')}</button>
        <button role="tab" aria-selected={legacy} className={tab(legacy)} onClick={() => setLegacy(true)}>{t('memoryPage.legacyTab')}</button>
      </div>
      {legacy ? <>
        <p className="text-[13px] text-deepseek-textSecondary">{t('memoryPage.legacyHint')}</p>
        <MemoryPanel />
      </> : !scope ? <div className="surface-card px-4 py-10 text-center text-[13px] text-deepseek-textSecondary">{t('memoryPage.noScope')}</div> : <>
        <p className="text-[13px] text-deepseek-textSecondary">{session ? t('memoryPage.scopeSession') : t('memoryPage.scopeProject')}</p>
        <div className="flex items-center gap-2">
          <div className="relative flex-1">
            <Search size={15} className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-deepseek-textTertiary" />
            <input type="search" aria-label={t('memoryPage.search')} placeholder={t('memoryPage.search')} className="field-control pl-9" value={query} onChange={e => setQuery(e.target.value)} />
          </div>
          <button className={secondaryButton} disabled={busy} onClick={() => setRevision(v => v + 1)}><RefreshCw size={14} className={busy ? 'animate-spin' : ''} />{t('memoryPage.refresh')}</button>
        </div>
        {error && <p role="alert" className="rounded-lg border border-danger/30 bg-danger-subtle px-3 py-2 text-[13px] text-danger">{error}</p>}
        {list && <div className="space-y-2">
          <p className="section-label px-1">{t('memoryPage.summary', { count: list.items.length, omitted: list.omitted })}</p>
          {list.diagnostics.map(d => <p role="alert" key={d.file} className="rounded-lg border border-warning/30 bg-warning-subtle px-3 py-2 text-[13px] text-warning">{d.file}: {d.message}</p>)}
          <ul className="surface-card divide-y divide-deepseek-border overflow-hidden">
            {list.items.length === 0 && <li className="px-4 py-8 text-center text-[13px] text-deepseek-textSecondary">{t('memoryPage.empty')}</li>}
            {list.items.map(item => <li key={item.id} className={`flex items-start gap-3 px-4 py-3 ${editing?.id === item.id ? 'bg-accent-subtle' : ''}`}>
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2">
                  <span className="truncate text-[14px] font-medium">{item.name}</span>
                  <span className="rounded-xs bg-deepseek-hover px-1.5 py-px text-[11px] text-deepseek-textSecondary">{item.type}</span>
                </div>
                {item.description && <p className="mt-0.5 line-clamp-2 text-[12px] text-deepseek-textSecondary">{item.description}</p>}
              </div>
              <button className={iconButton} aria-label={t('memoryPage.edit', { name: item.name })} title={t('memoryPage.edit', { name: item.name })} disabled={busy} onClick={() => { setEditing(item); setName(item.id); setContent(item.content); }}><Pencil size={14} /></button>
              <button className={`${iconButton} hover:bg-danger-subtle hover:text-danger`} aria-label={t('memoryPage.delete', { name: item.name })} title={t('memoryPage.delete', { name: item.name })} disabled={busy} onClick={() => { if (window.confirm(t('memoryPage.confirmDelete', { name: item.name }))) void mutate(() => fileMemoryApi.remove(scope, item)); }}><Trash2 size={14} /></button>
            </li>)}
          </ul>
        </div>}
        <form onSubmit={e => { e.preventDefault(); void mutate(() => fileMemoryApi.save(scope, name, content, editing?.version)); }} className="surface-card space-y-4 p-4">
          <h2 className="text-[14px] font-semibold">{editing ? t('memoryPage.editMemory') : t('memoryPage.newMemory')}</h2>
          <label className="block text-[13px] font-medium">{t('memoryPage.filename')}<input required className="field-control mt-1.5 font-mono font-normal" value={name} disabled={busy || !!editing} pattern="[a-z0-9][a-z0-9_-]*\.md" placeholder="preferences.md" onChange={e => setName(e.target.value)} /></label>
          <label className="block text-[13px] font-medium">{t('memoryPage.markdown')}<textarea required className="field-control mt-1.5 h-auto py-2 font-mono text-[12.5px] font-normal leading-5" rows={12} value={content} disabled={busy} onChange={e => setContent(e.target.value)} /></label>
          <p className="text-[12px] leading-[18px] text-deepseek-textSecondary">{t('memoryPage.formatHint')}</p>
          <div className="flex justify-end gap-2 border-t border-deepseek-border pt-4">
            {editing && <button type="button" className={secondaryButton} onClick={() => { setEditing(null); setName(''); setContent(template); }}>{t('memoryPage.cancelEdit')}</button>}
            <button disabled={busy} className="h-9 rounded-md bg-accent px-3.5 text-[13px] font-medium text-accent-on transition-colors hover:bg-accent-hover disabled:opacity-50">{t('memoryPage.save')}</button>
          </div>
        </form>
      </>}
    </section>
  </div>;
}
