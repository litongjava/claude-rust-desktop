import { useEffect, useState } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { listProjects, type Project } from '../api/projects';
import { useI18n } from '../hooks/useI18n';
interface Plugin { id:string; version:string; description:string; enabled:boolean; commands:string[] }
const command = <T,>(request:Record<string,unknown>) => invoke<T>('peripheral_command',{request});
const button='rounded border border-deepseek-border p-2 text-sm disabled:opacity-40';
const field='w-full rounded border border-deepseek-border bg-deepseek-bg p-2';
export default function InstalledPlugins() {
  const { t } = useI18n();
  const [items,setItems]=useState<Plugin[]>([]); const [projects,setProjects]=useState<Project[]>([]);
  const [registry,setRegistry]=useState(''); const [query,setQuery]=useState('');
  const [source,setSource]=useState(''); const [project,setProject]=useState(''); const [input,setInput]=useState('{}');
  const [confirmed,setConfirmed]=useState(false); const [busy,setBusy]=useState(false); const [error,setError]=useState(''); const [output,setOutput]=useState('');
  const refresh=async()=>setItems(await command<Plugin[]>({action:'plugins'}));
  useEffect(()=>{void refresh().catch(e=>setError(String(e)));void listProjects().then(p=>setProjects(p.filter(p=>!p.is_archived&&p.workspace_path&&p.folders.length>0&&p.folders.every(f=>f.trusted)))).catch(e=>setError(String(e)));},[]);
  const run=async(request:Record<string,unknown>)=>{setBusy(true);setError('');try{setOutput(JSON.stringify(await command(request),null,2));await refresh();}catch(e){setError(String(e));}finally{setBusy(false);}};
  return <section className="space-y-3 rounded border border-deepseek-border p-3">
    <h3>{t('installedPlugins.title')}</h3><p>{t('installedPlugins.intro')}</p>
    {error&&<p role="alert">{error}</p>}
    <input aria-label={t('installedPlugins.catalogAria')} className={field} value={registry} onChange={e=>setRegistry(e.target.value)} placeholder={t('installedPlugins.catalogPlaceholder')}/>
    <input aria-label={t('installedPlugins.searchAria')} className={field} value={query} onChange={e=>setQuery(e.target.value)} placeholder={t('installedPlugins.searchPlaceholder')}/>
    <button className={button} disabled={busy||!registry} onClick={()=>void run({action:'plugin_search',registry,query})}>{t('installedPlugins.search')}</button>
    <input aria-label={t('installedPlugins.sourceAria')} className={field} value={source} onChange={e=>setSource(e.target.value)} placeholder={t('installedPlugins.sourcePlaceholder')}/>
    <button className={button} disabled={busy||!source} onClick={()=>void run({action:'plugin_install',source,update:null})}>{t('installedPlugins.install')}</button>
    <p>{t('installedPlugins.legacyHelp')}</p>
    <button className={button} disabled={busy||!source} onClick={()=>void run({action:'plugin_import_legacy',source,preview:true})}>{t('installedPlugins.previewLegacy')}</button>
    <button className={button} disabled={busy||!source} onClick={()=>void run({action:'plugin_import_legacy',source,preview:false})}>{t('installedPlugins.importLegacy')}</button>
    <select aria-label={t('installedPlugins.projectAria')} className={field} value={project} disabled={busy} onChange={e=>{setProject(e.target.value);setConfirmed(false);}}><option value="">{t('installedPlugins.chooseProject')}</option>{projects.map(p=><option key={p.id} value={p.id}>{p.name}</option>)}</select>
    <textarea aria-label={t('installedPlugins.inputAria')} className={field} value={input} onChange={e=>setInput(e.target.value)}/>
    <label><input type="checkbox" checked={confirmed} onChange={e=>setConfirmed(e.target.checked)}/>{t('installedPlugins.allowNext')}</label>
    {items.map(p=><article key={p.id} className="space-y-2 border-t border-deepseek-border pt-2"><h4>{p.id} {p.version} · {p.enabled?t('installedPlugins.enabled'):t('installedPlugins.disabled')}</h4><p>{p.description}</p>
      <button className={button} onClick={()=>void command({action:'plugin_enable',id:p.id,enabled:!p.enabled}).then(refresh).catch(e=>setError(String(e)))}>{p.enabled?t('installedPlugins.disable'):t('installedPlugins.enable')}</button>
      <button className={button} disabled={busy||!source} onClick={()=>void run({action:'plugin_install',source,update:p.id})}>{t('installedPlugins.upgrade')}</button>
      <button className={button} disabled={busy} onClick={()=>void run({action:'plugin_remove',id:p.id})}>{t('installedPlugins.uninstall')}</button>
      {p.commands.map(name=><button key={name} className={button} disabled={busy||!p.enabled||!project||!confirmed} onClick={()=>{try{const value=JSON.parse(input);setConfirmed(false);void run({action:'plugin_run',id:p.id,command:name,input:value,project_id:project,confirmed:true});}catch(e){setError(String(e));}}}>{t('installedPlugins.run', { name })}</button>)}
    </article>)}
    {output&&<pre className="whitespace-pre-wrap break-all text-sm" role="status">{output}</pre>}
  </section>;
}
