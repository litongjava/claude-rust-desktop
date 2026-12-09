import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { useNavigate, useSearchParams } from 'react-router-dom';
import { FileText, FolderX, Loader2, PanelLeftClose, PanelLeftOpen, Save, X } from 'lucide-react';
import { getProjects, writeFileContent, type Project } from '../api';
import { readWorkspaceFile, type WorkspaceRoot, type WorkspaceScope } from '../api/workspaceFiles';
import { WorkspaceTree } from '../features/rightSidebar/RightSidebarFilesTab';
import { useWorkspaceRoots } from '../features/rightSidebar/files/useWorkspaceScope';
import { useProjectStore } from '../stores/useProjectStore';
import { useI18n } from '../hooks/useI18n';
import { getErrorMessage } from '../utils/errorHelpers';

interface CodeTab {
  id: string;
  name: string;
  path: string;
  status: 'loading' | 'ready' | 'readonly' | 'error';
  content: string;
  original: string;
  error?: string;
}

const projectFolder = (project: Project) => project.workspace_path || project.folders?.[0]?.path || '';

/**
 * Project file browser and lightweight editor. Files come from the project's
 * workspace roots (lazily listed, like the right sidebar); edits are saved back
 * to the same absolute path.
 */
const CodeWorkspace: React.FC = () => {
  const { t } = useI18n();
  const navigate = useNavigate();
  const [params] = useSearchParams();
  const pendingProjectId = useProjectStore(s => s.pendingProjectId);
  const [projects, setProjects] = useState<Project[] | null>(null);
  const [projectId, setProjectId] = useState<string>(params.get('project') || pendingProjectId || '');
  const [tabs, setTabs] = useState<CodeTab[]>([]);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [showExplorer, setShowExplorer] = useState(true);
  const [saving, setSaving] = useState(false);
  const [status, setStatus] = useState<{ tone: 'ok' | 'error'; text: string } | null>(null);

  useEffect(() => {
    let cancelled = false;
    getProjects()
      .then(list => {
        if (cancelled) return;
        const usable = list.filter(p => !p.is_archived && projectFolder(p));
        setProjects(usable);
        setProjectId(current => usable.some(p => p.id === current) ? current : usable.length === 1 ? usable[0].id : '');
      })
      .catch(() => { if (!cancelled) setProjects([]); });
    return () => { cancelled = true; };
  }, []);

  const scope = useMemo<WorkspaceScope>(() => projectId ? { projectId } : {}, [projectId]);
  const { roots, loading: rootsLoading, error: rootsError, refresh: refreshRoots } = useWorkspaceRoots(scope);
  useEffect(() => { setTabs([]); setActiveId(null); setStatus(null); }, [projectId]);

  const active = tabs.find(tab => tab.id === activeId) || null;
  const dirty = (tab: CodeTab) => tab.status === 'ready' && tab.content !== tab.original;

  const openFile = useCallback((root: WorkspaceRoot, relativePath: string) => {
    const id = `${root.rootId}:${relativePath}`;
    setActiveId(id);
    setTabs(prev => {
      if (prev.some(tab => tab.id === id)) return prev;
      return [...prev, {
        id, name: relativePath.split('/').pop() || relativePath, path: `${root.path.replace(/[/\\]+$/, '')}/${relativePath}`,
        status: 'loading', content: '', original: '',
      }];
    });
    readWorkspaceFile(scope, { rootId: root.rootId, relativePath })
      .then(file => setTabs(prev => prev.map(tab => tab.id !== id || tab.status !== 'loading' ? tab : (
        file.binary || file.truncated || file.content === null
          ? { ...tab, status: 'readonly', content: file.content || '', original: file.content || '' }
          : { ...tab, status: 'ready', content: file.content, original: file.content }
      ))))
      .catch(error => setTabs(prev => prev.map(tab => tab.id === id ? { ...tab, status: 'error', error: getErrorMessage(error) } : tab)));
  }, [scope]);

  const save = useCallback(async () => {
    if (!active || !dirty(active) || saving) return;
    setSaving(true);
    try {
      await writeFileContent(active.path, active.content);
      setTabs(prev => prev.map(tab => tab.id === active.id ? { ...tab, original: active.content } : tab));
      setStatus({ tone: 'ok', text: t('codeWorkspace.saved') });
      window.setTimeout(() => setStatus(current => current?.tone === 'ok' ? null : current), 2000);
    } catch (error) {
      setStatus({ tone: 'error', text: t('codeWorkspace.saveFailed', { message: getErrorMessage(error) }) });
    } finally {
      setSaving(false);
    }
  }, [active, saving, t]);

  const closeTab = (tab: CodeTab) => {
    if (dirty(tab) && !window.confirm(t('codeWorkspace.closeConfirm', { name: tab.name }))) return;
    setTabs(prev => {
      const index = prev.findIndex(item => item.id === tab.id);
      const next = prev.filter(item => item.id !== tab.id);
      if (activeId === tab.id) setActiveId(next[Math.min(index, next.length - 1)]?.id ?? null);
      return next;
    });
  };

  const onEditorKeyDown = (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
      event.preventDefault();
      void save();
    }
  };

  const selectedRelative = active ? active.id.slice(active.id.indexOf(':') + 1) : null;
  const selectedRoot = active ? active.id.slice(0, active.id.indexOf(':')) : null;

  const renderExplorer = () => {
    if (projects === null || (projectId && rootsLoading)) return <p role="status" className="p-3 text-[12px] text-deepseek-textSecondary">{t('codeWorkspace.loading')}</p>;
    if (!projectId) return <p className="p-3 text-[12px] text-deepseek-textSecondary">{t('codeWorkspace.pickHint')}</p>;
    if (rootsError) return <div role="alert" className="p-3 text-[12px] text-danger">{rootsError} <button className="underline" onClick={refreshRoots}>{t('memoryPage.refresh')}</button></div>;
    if (!roots.length) return <p className="p-3 text-[12px] text-deepseek-textSecondary">{t('rightSidebar.filesNoWorkspaceDescription')}</p>;
    return roots.map(root => <WorkspaceTree key={`${root.rootId}:${root.path}`} scope={scope} root={root} revision={0}
      selected={selectedRoot === root.rootId ? selectedRelative : null} onOpen={relative => openFile(root, relative)} />);
  };

  if (projects && projects.length === 0) {
    return <div className="flex h-full flex-1 items-center justify-center bg-deepseek-bg p-6">
      <div className="max-w-sm text-center">
        <FolderX size={28} className="mx-auto mb-3 text-deepseek-textTertiary" />
        <p className="text-[13px] text-deepseek-textSecondary">{t('codeWorkspace.noProjects')}</p>
        <button onClick={() => navigate('/projects')} className="mt-4 h-9 rounded-md bg-accent px-3.5 text-[13px] font-medium text-accent-on hover:bg-accent-hover">{t('codeWorkspace.openProjects')}</button>
      </div>
    </div>;
  }

  return (
    <div className="flex h-full flex-1 flex-col bg-deepseek-bg text-deepseek-text">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-deepseek-border px-3">
        <button onClick={() => setShowExplorer(v => !v)} aria-label={t('codeWorkspace.toggleExplorer')} title={t('codeWorkspace.toggleExplorer')} className="rounded-md p-1.5 text-deepseek-textSecondary hover:bg-deepseek-hover hover:text-deepseek-text">
          {showExplorer ? <PanelLeftClose size={15} /> : <PanelLeftOpen size={15} />}
        </button>
        <select aria-label={t('codeWorkspace.project')} value={projectId} onChange={e => setProjectId(e.target.value)} className="field-control h-8 w-auto min-w-[200px] max-w-[320px] text-[13px]">
          {!projectId && <option value="">{t('codeWorkspace.chooseProject')}</option>}
          {(projects || []).map(project => <option key={project.id} value={project.id}>{project.name}</option>)}
        </select>
        <div className="flex-1" />
        {status && <span role="status" className={`text-[12px] ${status.tone === 'error' ? 'text-danger' : 'text-success'}`}>{status.text}</span>}
        {active && dirty(active) && <span className="text-[12px] text-deepseek-textSecondary">{t('codeWorkspace.unsaved')}</span>}
        <button onClick={() => void save()} disabled={!active || !dirty(active) || saving} title={t('codeWorkspace.saveShortcut')}
          className="inline-flex h-8 items-center gap-1.5 rounded-md bg-accent px-3 text-[13px] font-medium text-accent-on transition-colors hover:bg-accent-hover disabled:bg-deepseek-btnHover disabled:text-deepseek-textTertiary">
          {saving ? <Loader2 size={13} className="animate-spin" /> : <Save size={13} />}{saving ? t('codeWorkspace.saving') : t('codeWorkspace.save')}
        </button>
      </div>

      <div className="flex min-h-0 flex-1">
        {showExplorer && <aside className="w-[260px] shrink-0 overflow-auto border-r border-deepseek-border bg-deepseek-sidebar">{renderExplorer()}</aside>}

        <div className="flex min-w-0 flex-1 flex-col">
          {tabs.length > 0 && <div role="tablist" className="flex shrink-0 overflow-x-auto border-b border-deepseek-border bg-deepseek-sidebar">
            {tabs.map(tab => <div key={tab.id} role="tab" aria-selected={tab.id === activeId} title={tab.path} onClick={() => setActiveId(tab.id)}
              className={`group flex h-9 shrink-0 cursor-pointer items-center gap-1.5 border-r border-deepseek-border px-3 text-[12px] ${tab.id === activeId ? 'bg-deepseek-bg text-deepseek-text shadow-[inset_0_-2px_0_var(--bg-deepseek-accent)]' : 'text-deepseek-textSecondary hover:text-deepseek-text'}`}>
              <FileText size={12} className="shrink-0" />
              <span className="max-w-[160px] truncate">{tab.name}</span>
              {dirty(tab) && <span aria-hidden className="h-1.5 w-1.5 rounded-full bg-accent" />}
              <button aria-label={t('codeWorkspace.close', { name: tab.name })} onClick={e => { e.stopPropagation(); closeTab(tab); }}
                className="rounded p-0.5 text-deepseek-textTertiary opacity-0 hover:bg-deepseek-hover hover:text-deepseek-text group-hover:opacity-100 focus-visible:opacity-100"><X size={11} /></button>
            </div>)}
          </div>}

          {!active ? (
            <div className="flex flex-1 items-center justify-center p-6 text-center">
              <div>
                <FileText size={28} className="mx-auto mb-3 text-deepseek-textTertiary" />
                <p className="text-[14px] font-medium">{t('codeWorkspace.emptyTitle')}</p>
                <p className="mt-1 text-[13px] text-deepseek-textSecondary">{t('codeWorkspace.emptyHint')}</p>
              </div>
            </div>
          ) : active.status === 'loading' ? (
            <p role="status" className="p-4 text-[13px] text-deepseek-textSecondary">{t('codeWorkspace.loading')}</p>
          ) : active.status === 'error' ? (
            <p role="alert" className="m-4 rounded-lg border border-danger/30 bg-danger-subtle px-3 py-2 text-[13px] text-danger">{t('codeWorkspace.loadFailed', { message: active.error || '' })}</p>
          ) : (
            <div className="flex min-h-0 flex-1 flex-col">
              {active.status === 'readonly' && <p className="border-b border-deepseek-border bg-warning-subtle px-4 py-1.5 text-[12px] text-warning">{t('codeWorkspace.readOnly')}</p>}
              <textarea
                aria-label={active.name}
                value={active.content}
                readOnly={active.status === 'readonly'}
                onKeyDown={onEditorKeyDown}
                onChange={e => { const content = e.target.value; setTabs(prev => prev.map(tab => tab.id === active.id ? { ...tab, content } : tab)); }}
                spellCheck={false}
                className="min-h-0 flex-1 resize-none border-0 bg-deepseek-bg p-4 font-mono text-[13px] leading-[1.6] text-deepseek-text outline-none"
              />
              <div className="flex h-7 shrink-0 items-center justify-between border-t border-deepseek-border bg-deepseek-sidebar px-3 text-[11px] text-deepseek-textTertiary">
                <span className="truncate font-mono">{active.path}</span>
                <span className="shrink-0 pl-3">{t('codeWorkspace.lines', { count: active.content.split('\n').length })}</span>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};

export default CodeWorkspace;
