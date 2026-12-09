import { useEffect, useRef, useState, type ReactNode } from 'react';
import { ChevronDown, Folder, FolderPlus, Laptop, Plus, X } from 'lucide-react';
import { getProject, getProjects, Project, updateProject } from '../../api';
import CreateProjectDialog from './CreateProjectDialog';
import TrustProjectDialog from './TrustProjectDialog';
import FolderFields from './FolderFields';
import { useWorkspaceModeStore } from '../../stores/useWorkspaceModeStore';
import { useI18n } from '../../hooks/useI18n';

export default function ProjectWorkspaceBar({ projectId, onSelect, disabled = false, menuPlacement = 'above', children }: {
  projectId: string | null; onSelect: (project: Project) => void | Promise<void>; disabled?: boolean; menuPlacement?: 'above' | 'below';
  children?: ReactNode;
}) {
  const { t } = useI18n();
  const [projects, setProjects] = useState<Project[]>([]);
  const [selected, setSelected] = useState<Project | null>(null);
  const [open, setOpen] = useState(false);
  const [creating, setCreating] = useState(false);
  const [trusting, setTrusting] = useState<Project | null>(null);
  const [editingFolders, setEditingFolders] = useState<string[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const menuRef = useRef<HTMLDivElement>(null);
  const workspaceMode = useWorkspaceModeStore(s => s.mode);
  useEffect(() => {
    let cancelled = false;
    const refresh = async () => {
      try {
        const [list, project] = await Promise.all([getProjects(), projectId ? getProject(projectId) : Promise.resolve(null)]);
        if (!cancelled) {
          setProjects(list.filter(p => !p.is_archived)); setSelected(project);
          if (workspaceMode === 'code' && project && !project.is_archived) {
            useWorkspaceModeStore.getState().setLastCodeProjectId(project.id);
          }
        }
      } catch (error) { if (!cancelled) setError(error instanceof Error ? error.message : String(error)); }
    };
    refresh();
    window.addEventListener('projectsChanged', refresh);
    return () => { cancelled = true; window.removeEventListener('projectsChanged', refresh); };
  }, [projectId, workspaceMode]);
  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => { if (!menuRef.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener('mousedown', close);
    return () => document.removeEventListener('mousedown', close);
  }, [open]);
  const choose = async (project: Project) => {
    setOpen(false); setError('');
    if (!project.folders?.length) {
      setSelected(project); setEditingFolders([]); return;
    }
    if (project.folders.some(f => !f.trusted)) { setTrusting(project); return; }
    setBusy(true);
    try { await onSelect(project); setSelected(project); setCreating(false); setTrusting(null); }
    catch (error) { setError(error instanceof Error ? error.message : String(error)); throw error; }
    finally { setBusy(false); }
  };
  const saveFolders = async (folders: string[]) => {
    if (!selected || !folders.length || busy) return;
    setBusy(true); setError('');
    try {
      const project: Project = await updateProject(selected.id, { folders });
      setSelected(project); setEditingFolders(null);
      window.dispatchEvent(new Event('projectsChanged'));
      if (project.folders.some(f => !f.trusted)) setTrusting(project);
    } catch (error) { setError(error instanceof Error ? error.message : String(error)); }
    finally { setBusy(false); }
  };
  const folders = selected?.folders || [];
  // A single source folder often supplies the project name; show that label once.
  const folderName = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() || path;
  const projectRepresentsFolder = folders.length === 1 && folderName(folders[0].path) === selected?.name;
  const visibleFolders = projectRepresentsFolder ? [] : folders;
  const buttonClass = 'flex h-8 items-center gap-1.5 rounded-md border border-deepseek-border bg-deepseek-input px-2.5 text-[13px] text-deepseek-text transition-colors hover:border-deepseek-borderStrong hover:bg-deepseek-hover disabled:opacity-40';
  return <div className="mb-2 text-deepseek-text" data-project-workspace>
    <div className="flex flex-wrap items-center gap-2">
      <span className="flex h-8 items-center gap-1.5 rounded-md border border-deepseek-border bg-deepseek-subtle px-2.5 text-[13px] text-deepseek-textSecondary"><Laptop size={14} /> {t('chatChrome.local')}</span>
      <div className="relative" ref={menuRef}>
        <button type="button" data-project-select aria-label={t('chatChrome.selectProject')} aria-expanded={open} title={projectRepresentsFolder ? folders[0].path : selected?.name} disabled={disabled || busy} onClick={() => setOpen(!open)} className={buttonClass}><Folder size={13} />{selected?.name || t('chatChrome.selectProject')}<ChevronDown size={12} /></button>
        {open && <div className={`absolute left-0 ${menuPlacement === 'above' ? 'bottom-full mb-2' : 'top-full mt-2'} w-64 max-h-72 overflow-y-auto rounded-lg border border-deepseek-border bg-deepseek-input p-1 shadow-elev-lg z-50`}>
          {projects.map(project => <button type="button" key={project.id} onClick={() => { choose(project).catch(() => {}); }} className="flex h-8 w-full items-center gap-2 rounded-md px-2 text-left text-[13px] hover:bg-deepseek-hover"><Folder size={14} /><span className="truncate">{project.name}</span>{project.id === projectId && <span className="ml-auto">✓</span>}</button>)}
          {!projects.length && <p className="px-3 py-2 text-xs text-deepseek-textSecondary">{t('chatChrome.noProjects')}</p>}
          <button type="button" onClick={() => { setOpen(false); setCreating(true); }} className="mt-1 flex h-8 w-full items-center gap-2 rounded-md px-2 text-[13px] text-accent-text hover:bg-deepseek-hover"><Plus size={14} /> {t('chatChrome.createProject')}</button>
        </div>}
      </div>
      {children}
      {visibleFolders.map(folder => <span key={folder.path} title={folder.path} className="flex h-8 max-w-[220px] items-center gap-1 rounded-md border border-deepseek-border bg-deepseek-input px-2.5 text-[13px]">
        <Folder size={13} className="shrink-0" /><span className="truncate">{folderName(folder.path)}</span>
        <button type="button" disabled={disabled || busy || folders.length <= 1} aria-label={t('chatChrome.removeFolder', { path: folder.path })} title={folders.length <= 1 ? t('chatChrome.keepOneFolder') : t('chatChrome.removeFolderTitle')} onClick={() => saveFolders(folders.filter(f => f.path !== folder.path).map(f => f.path))} className="rounded hover:bg-deepseek-hover disabled:opacity-25"><X size={12} /></button>
      </span>)}
      {selected && <button type="button" aria-label={t('chatChrome.addFolders')} title={t('chatChrome.addFoldersTitle')} disabled={disabled || busy} onClick={() => setEditingFolders(folders.map(f => f.path))} className={buttonClass}><FolderPlus size={14} /></button>}
      {folders.some(f => !f.trusted) && <button type="button" disabled={disabled || busy} onClick={() => setTrusting(selected)} className="text-xs text-warning underline">{t('chatChrome.trustFolders')}</button>}
    </div>
    {error && <p role="alert" className="mt-2 text-xs text-danger">{error}</p>}
    {creating && <CreateProjectDialog onClose={() => setCreating(false)} onCreated={choose} />}
    {trusting && <TrustProjectDialog project={trusting} onTrusted={choose} onClose={() => setTrusting(null)} />}
    {editingFolders && <div className="fixed inset-0 z-[220] flex items-center justify-center bg-[var(--bg-overlay)] p-4">
      <div role="dialog" aria-modal="true" aria-labelledby="project-folders-title" className="w-[520px] max-w-full max-h-[85vh] overflow-y-auto rounded-xl border border-deepseek-border bg-deepseek-input p-5 shadow-elev-xl">
        <h2 id="project-folders-title" className="mb-4 text-[15px] font-semibold">{t('chatChrome.projectFolders')}</h2>
        <FolderFields folders={editingFolders} onChange={setEditingFolders} disabled={busy} />
        {error && <p role="alert" className="mt-3 text-sm text-danger">{error}</p>}
        <div className="mt-5 flex justify-end gap-3">
          <button type="button" disabled={busy} onClick={() => setEditingFolders(null)} className="btn btn-secondary">{t('chatChrome.cancel')}</button>
          <button type="button" disabled={busy || !editingFolders.length} onClick={() => saveFolders(editingFolders)} className="btn btn-primary">{t('chatChrome.saveFolders')}</button>
        </div>
      </div>
    </div>}
  </div>;
}
