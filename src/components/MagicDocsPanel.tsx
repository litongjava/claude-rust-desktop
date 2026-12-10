import { useEffect, useState } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { listProjects, type Project } from '../api/projects';
import { startVisiblePolling } from '../hooks/useVisiblePolling';
import { useI18n } from '../hooks/useI18n';

interface Document { id:string; path:string; title:string; auto_update:boolean; update_count:number }
interface Preview { id:string; document_id:string; original:string; proposed:string; diff?:string }
interface Snapshot { include_conversations?:boolean; documents:Document[]; previews:Preview[]; services:{name:string;state:string;error:string|null}[] }
const button = 'btn btn-secondary';
const field = 'field-control w-full';

export default function MagicDocsPanel() {
  const { t } = useI18n();
  const [projects, setProjects] = useState<Project[]>([]);
  const [project, setProject] = useState('');
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [legacy,setLegacy]=useState('');
  const [file, setFile] = useState('');
  const [provider, setProvider] = useState('');
  const [model, setModel] = useState('');
  const [context, setContext] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const command = (operation:Record<string,unknown>) => invoke('peripheral_command', { request:{ action:'magic', project_id:project, operation } });
  useEffect(() => { void listProjects().then(items => setProjects(items.filter(p => !p.is_archived && p.workspace_path && p.folders.length > 0 && p.folders.every(f => f.trusted)))).catch(e => setError(String(e))); }, []);
  useEffect(() => {
    setSnapshot(null); if (!project) return;
    let active = true;
    const refresh = () => invoke<Snapshot>('peripheral_command', {request:{action:'magic',project_id:project,operation:{action:'list'}}}).then(data => {if(active)setSnapshot(data);}).catch(e=>{if(active)setError(String(e));});
    const stop = startVisiblePolling(refresh, 2000);
    return () => { active=false; stop(); };
  }, [project]);
  const run = async (operation:Record<string,unknown>, message:string) => {
    setBusy(true); setError(''); setNotice('');
    try { await command(operation); setSnapshot(await command({action:'list'}) as Snapshot); setNotice(message); }
    catch (failure) { setError(String(failure)); } finally { setBusy(false); }
  };
  const running = (name:string) => snapshot?.services.some(s=>s.name===name && ['running','stopping'].includes(s.state));
  return <section className="space-y-3 text-[13px]">
    <p className="text-deepseek-textSecondary">{t('services.magicDocs.description')} <code># MAGIC DOC: {t('services.magicDocs.headingTitle')}</code></p>
    {error && <p role="alert" className="text-red-500">{error}</p>}{notice && <p role="status">{notice}</p>}
    <select aria-label={t('services.magicDocs.project')} className={field} value={project} disabled={busy} onChange={e=>{setProject(e.target.value);setError('');}}><option value="">{t('services.chooseProject')}</option>{projects.map(p=><option key={p.id} value={p.id}>{p.name}</option>)}</select>
    <input aria-label={t('services.magicDocs.legacyFile')} className={field} value={legacy} onChange={e=>setLegacy(e.target.value)} placeholder={t('services.magicDocs.legacyPlaceholder')}/>
    <button className={button} disabled={busy||!project||!legacy} onClick={()=>void run({action:'import_legacy',source:legacy,preview:true},t('services.magicDocs.legacyPreviewed'))}>{t('services.magicDocs.legacyPreview')}</button>
    <button className={button} disabled={busy||!project||!legacy} onClick={()=>void run({action:'import_legacy',source:legacy,preview:false},t('services.magicDocs.legacyImported'))}>{t('services.magicDocs.legacyImport')}</button>
    <input aria-label={t('services.magicDocs.path')} className={field} value={file} onChange={e=>setFile(e.target.value)} placeholder={t('services.magicDocs.pathPlaceholder')} />
    <button className={button} disabled={busy||!project||!file} onClick={()=>void run({action:'check',file},t('services.magicDocs.registered'))}>{t('services.magicDocs.register')}</button>
    <input aria-label={t('services.providerId')} className={field} value={provider} onChange={e=>setProvider(e.target.value)} placeholder={t('services.providerPlaceholder')} />
    <input aria-label={t('services.modelId')} className={field} value={model} onChange={e=>setModel(e.target.value)} placeholder={t('services.modelPlaceholder')} />
    <textarea aria-label={t('services.magicDocs.context')} className={field} rows={4} value={context} onChange={e=>setContext(e.target.value)} placeholder={t('services.magicDocs.contextPlaceholder')} />
    <label className="flex gap-2 text-sm"><input type="checkbox" disabled={busy||!project} checked={snapshot?.include_conversations ?? false} onChange={e=>void run({action:'context_config',enabled:e.target.checked},t('services.magicDocs.conversationsSaved'))} />{t('services.magicDocs.includeConversations')}</label>
    {snapshot?.documents.map(doc=><article key={doc.id} className="space-y-2 rounded-lg border border-deepseek-border p-3">
      <p>{t('services.magicDocs.documentLine', { title: doc.title, count: doc.update_count })}</p><p className="break-all text-xs">{doc.path}</p>
      <button className={button} disabled={busy||!provider||!model} onClick={()=>void run({action:'update',id:doc.id,new_context:context,provider,model},t('services.magicDocs.previewReady'))}>{t('services.magicDocs.generatePreview')}</button>
      <label className="flex gap-2 text-sm"><input type="checkbox" disabled={busy} checked={doc.auto_update} onChange={e=>void run({action:'auto',id:doc.id,enabled:e.target.checked},t('services.magicDocs.autoSaved'))} />{t('services.magicDocs.allowAuto')}</label>
      {snapshot.previews.filter(p=>p.document_id===doc.id).map(p=><div key={p.id} className="space-y-2">
        {p.diff && <details open><summary>{t('services.magicDocs.diff')}</summary><pre className="max-h-80 overflow-auto whitespace-pre-wrap text-xs">{p.diff}</pre></details>}
        <div className="grid gap-3 md:grid-cols-2"><div><h4>{t('services.magicDocs.original')}</h4><pre className="max-h-80 overflow-auto whitespace-pre-wrap text-xs">{p.original}</pre></div><div><h4>{t('services.magicDocs.proposed')}</h4><pre className="max-h-80 overflow-auto whitespace-pre-wrap text-xs">{p.proposed}</pre></div></div>
        <button className={button} disabled={busy} onClick={()=>void run({action:'apply',id:p.id},t('services.magicDocs.applied'))}>{t('services.magicDocs.apply')}</button>
      </div>)}
    </article>)}
    <p className="text-xs text-deepseek-textSecondary">{t('services.magicDocs.autoHelp')}</p>
    <div className="flex flex-wrap gap-2">
      <button className={button} disabled={busy||!project||!provider||!model||running('magic-docs')} onClick={()=>void run({action:'start',provider,model,interval:3600},t('services.magicDocs.autoStarted'))}>{t('services.magicDocs.startAuto')}</button>
      <button className={button} disabled={!running('magic-docs')} onClick={()=>void run({action:'stop',automatic:true},t('services.magicDocs.autoStopped'))}>{t('services.magicDocs.stopAuto')}</button>
      <button className={button} disabled={!running('magic-docs-update')} onClick={()=>void run({action:'stop',automatic:false},t('services.magicDocs.previewCancelled'))}>{t('services.magicDocs.cancelPreview')}</button>
      <button className={button} disabled={busy||!project} onClick={()=>{if(window.confirm(t('services.magicDocs.clearConfirm')))void run({action:'clear'},t('services.magicDocs.cleared'));}}>{t('services.magicDocs.clear')}</button>
    </div>
    {snapshot?.services.filter(s=>s.name.startsWith('magic-docs')).map(s=><p key={s.name} className="text-xs">{s.name}: {s.state}{s.error&&<span role="alert"> — {s.error}</span>}</p>)}
  </section>;
}
