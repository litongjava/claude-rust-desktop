import { useEffect, useState } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { listProjects, type Project } from '../api/projects';
import { startVisiblePolling } from '../hooks/useVisiblePolling';
import { useI18n } from '../hooks/useI18n';

interface Task { cron_id: string; description: string; prompt: string; schedule: string; state: string; output: string | null; error: string | null }
interface Service { name: string; state: string; error: string | null }
const command = <T,>(request: Record<string, unknown>) => invoke<T>('peripheral_command', { request });
const field = 'field-control w-full';
const button = 'btn btn-secondary';
export default function ScheduledPromptsPanel() {
  const { t } = useI18n();
  const [projects, setProjects] = useState<Project[]>([]); const [project, setProject] = useState('');
  const [tasks, setTasks] = useState<Task[]>([]); const [services, setServices] = useState<Service[]>([]);
  const [schedule, setSchedule] = useState('0 9 * * *'); const [prompt, setPrompt] = useState('');
  const [provider, setProvider] = useState(''); const [model, setModel] = useState('');
  const [busy, setBusy] = useState(false); const [error, setError] = useState('');
  useEffect(() => { void listProjects().then(items => setProjects(items.filter(p => !p.is_archived && p.workspace_path && p.folders.length > 0 && p.folders.every(f => f.trusted)))).catch(e => setError(String(e))); }, []);
  useEffect(() => {
    let active = true; setTasks([]);
    const refresh = async () => {
      try {
        const status = await command<{services: Service[]}>({action:'status'});
        if (active) setServices(status.services);
        if (project) {
          const data = await command<{tasks: Task[]}>({action:'cron',project_id:project,operation:{operation:'list'}});
          if (active) setTasks(data.tasks);
        }
      } catch (e) { if (active) setError(String(e)); }
    };
    const stop = startVisiblePolling(refresh, 2000);
    return () => { active = false; stop(); };
  }, [project]);
  const run = async (request: Record<string, unknown>) => {
    setBusy(true); setError('');
    try {
      await command(request);
      if (project) setTasks((await command<{tasks:Task[]}>({action:'cron',project_id:project,operation:{operation:'list'}})).tasks);
    } catch (e) { setError(String(e)); } finally { setBusy(false); }
  };
  const host = services.find(service => service.name === 'cron');
  return <section className="space-y-3 text-[13px]">
    <p className="text-deepseek-textSecondary">{t('services.schedules.description')}</p>
    {error && <p role="alert" className="text-red-500">{error}</p>}
    <select aria-label={t('services.schedules.project')} className={field} disabled={busy} value={project} onChange={e=>setProject(e.target.value)}><option value="">{t('services.chooseProject')}</option>{projects.map(p=><option key={p.id} value={p.id}>{p.name}</option>)}</select>
    <input aria-label={t('services.schedules.cron')} className={field} disabled={busy} value={schedule} onChange={e=>setSchedule(e.target.value)} />
    <textarea aria-label={t('services.schedules.prompt')} className={field} disabled={busy} value={prompt} onChange={e=>setPrompt(e.target.value)} />
    <button className="btn btn-primary" disabled={busy||!project||!prompt||!schedule} onClick={()=>void run({action:'cron',project_id:project,operation:{operation:'create',schedule,prompt}})}>{t('services.schedules.create')}</button>
    <input aria-label={t('services.schedules.provider')} className={field} disabled={busy} value={provider} onChange={e=>setProvider(e.target.value)} placeholder={t('services.providerPlaceholder')} />
    <input aria-label={t('services.schedules.model')} className={field} disabled={busy} value={model} onChange={e=>setModel(e.target.value)} placeholder={t('services.modelPlaceholder')} />
    <div className="flex flex-wrap gap-2">
      <button className={button} disabled={busy||!project||!provider||!model||host?.state==='running'} onClick={()=>void run({action:'cron_start',project_id:project,provider,model})}>{t('services.schedules.start')}</button>
      <button className={button} disabled={busy||host?.state!=='running'} onClick={()=>void run({action:'cron_stop'})}>{t('services.schedules.stop')}</button>
    </div>
    <p role="status">{t('services.schedules.host', { state: host?.state || t('services.schedules.notRunning') })} {host?.error}</p>
    {tasks.map(task=><details key={task.cron_id}><summary>{task.description||task.cron_id} · {task.schedule} · {task.state}</summary><p>{task.prompt}</p><pre className="max-h-80 overflow-auto whitespace-pre-wrap">{task.output || task.error}</pre><button className={button} disabled={busy||task.state==='running'} onClick={()=>void run({action:'cron',project_id:project,operation:{operation:'delete',cron_id:task.cron_id}})}>{t('services.schedules.delete')}</button></details>)}
  </section>;
}
