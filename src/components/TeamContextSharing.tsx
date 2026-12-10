import {useEffect,useState} from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import {listProjects,type Project} from '../api/projects';
import { useI18n } from '../hooks/useI18n';
interface Sharing {team:string;endpoint:string;enabled:boolean}
export default function TeamContextSharing() {
  const { t } = useI18n();
  const [projects,setProjects]=useState<Project[]>([]);const [project,setProject]=useState('');const [sharing,setSharing]=useState<Sharing|null>(null);const [busy,setBusy]=useState(false);const [error,setError]=useState('');
  useEffect(()=>{void listProjects().then(p=>setProjects(p.filter(p=>!p.is_archived&&p.workspace_path&&p.folders.length>0&&p.folders.every(f=>f.trusted)))).catch(e=>setError(String(e)));},[]);
  useEffect(()=>{let active=true;setSharing(null);if(project)void invoke<Sharing|null>('peripheral_command',{request:{action:'team_context',project_id:project,enabled:null}}).then(s=>{if(active)setSharing(s);}).catch(e=>{if(active)setError(String(e));});return()=>{active=false;};},[project]);
  return <section className="space-y-2 text-[13px]"><p className="text-deepseek-textSecondary">{t('services.teamContext.description')}</p>
    <select aria-label={t('services.teamContext.project')} className="field-control w-full" disabled={busy} value={project} onChange={e=>setProject(e.target.value)}><option value="">{t('services.chooseProject')}</option>{projects.map(p=><option key={p.id} value={p.id}>{p.name}</option>)}</select>
    <p>{sharing?.enabled?t('services.teamContext.allowed', { team: sharing.team, endpoint: sharing.endpoint }):t('services.teamContext.off')}</p>
    <button className="btn btn-secondary" disabled={busy||!project} onClick={async()=>{setBusy(true);setError('');try{setSharing(await invoke<Sharing>('peripheral_command',{request:{action:'team_context',project_id:project,enabled:!sharing?.enabled}}));}catch(e){setError(String(e));}finally{setBusy(false);}}}>{sharing?.enabled?t('services.teamContext.disable'):t('services.teamContext.enable')}</button>
    {error&&<p role="alert" className="text-red-500">{error}</p>}
  </section>;
}
