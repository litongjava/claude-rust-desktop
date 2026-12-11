import {useEffect,useState} from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import {listProjects,type Project} from '../api/projects';
import { useI18n } from '../hooks/useI18n';
export default function LegacySessionImport() {
 const { t } = useI18n();
 const [projects,setProjects]=useState<Project[]>([]);const [project,setProject]=useState('');const [source,setSource]=useState('');const [busy,setBusy]=useState(false);const [result,setResult]=useState('');const [error,setError]=useState('');
 useEffect(()=>{void listProjects().then(p=>setProjects(p.filter(p=>!p.is_archived&&p.workspace_path&&p.folders.length>0&&p.folders.every(f=>f.trusted)))).catch(e=>setError(String(e)));},[]);
 const [previewed,setPreviewed]=useState(false);
 const reset=()=>{setPreviewed(false);setResult('');setError('');};
 const run=async(preview:boolean)=>{
   setBusy(true);reset();
   try {
     const report=await invoke('peripheral_command',{request:{action:'session_import',source,project_id:project,preview}});
     setResult(JSON.stringify(report,null,2));setPreviewed(preview);
     if(!preview)window.dispatchEvent(new CustomEvent('conversationCreated'));
   }catch(e){setError(String(e));}finally{setBusy(false);}
 };
 return <section className="space-y-2 text-[13px]"><p className="text-deepseek-textSecondary">{t('services.sessionImport.description')}</p>
 <select aria-label={t('services.sessionImport.project')} className="field-control w-full" disabled={busy} value={project} onChange={e=>{setProject(e.target.value);reset();}}><option value="">{t('services.chooseProject')}</option>{projects.map(p=><option key={p.id} value={p.id}>{p.name}</option>)}</select>
 <input aria-label={t('services.sessionImport.source')} className="field-control w-full" disabled={busy} value={source} onChange={e=>{setSource(e.target.value);reset();}} placeholder={t('services.sessionImport.placeholder')}/>
 <div className="flex flex-wrap gap-2">
 <button className="btn btn-secondary" disabled={busy||!project||!source} onClick={()=>void run(true)}>{t('services.sessionImport.preview')}</button>
 <button className="btn btn-primary" disabled={busy||!previewed} onClick={()=>void run(false)}>{t('services.sessionImport.import')}</button>
 </div>
 {error&&<p role="alert" className="text-red-500">{error}</p>}{result&&<pre role="status" className="whitespace-pre-wrap break-all text-xs">{result}</pre>}
 </section>;
}
