import { useEffect, useRef, useState } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { useI18n } from '../hooks/useI18n';

const field = 'field-control w-full';
const button = 'btn btn-secondary';
const command = <T,>(request: Record<string, unknown>) => invoke<T>('peripheral_command', { request });
interface Plan { destination: string; files: {path:string;content:string}[]; commands: string[] }
export default function ProjectRemotePanel() {
  const { t } = useI18n();
  const [parent, setParent] = useState(''); const [name, setName] = useState('');
  const [template, setTemplate] = useState('basic'); const [templateFile, setTemplateFile] = useState('');
  const [variables, setVariables] = useState('{}');
  const [git, setGit] = useState(true); const [vscode, setVscode] = useState(false);
  const [plan, setPlan] = useState<Plan | null>(null); const [allowCommands, setAllowCommands] = useState(false);
  const [busy, setBusy] = useState(false); const [error, setError] = useState(''); const [result, setResult] = useState('');
  const [kind, setKind] = useState('http'); const [confirmed, setConfirmed] = useState(false);
  const [networkJson, setNetworkJson] = useState('{"endpoint":"http://127.0.0.1:8080/","method":"GET","headers":{},"body":null,"timeout_secs":30}');
  const [sshConfig, setSshConfig] = useState('{"host":"localhost","username":"user","port":22,"timeout_secs":30}');
  const [sshOperation, setSshOperation] = useState('{"action":"check"}'); const [job, setJob] = useState('');
  const activeJob = useRef('');
  useEffect(() => () => {
    if (activeJob.current) void command({action:'network_cancel',id:activeJob.current}).catch(() => {});
  }, []);
  const reset = () => { setPlan(null); setAllowCommands(false); };
  const run = async (operation: () => Promise<void>) => { setBusy(true); setError(''); setResult(''); try { await operation(); } catch(e) { setError(String(e)); } finally { setBusy(false); } };
  const scaffold = async (preview: boolean) => {
    const response = await command<Plan | {created:string}>({action:'project_scaffold',parent,name,template,template_file:templateFile||null,variables:JSON.parse(variables),git,vscode,preview,allow_commands:allowCommands});
    if (preview) setPlan(response as Plan); else { setResult(t('services.project.created', { path: (response as {created:string}).created })); reset(); }
  };
  const check = 'flex items-center gap-2';
  return <section className="space-y-3 text-[13px]">
    {error && <p role="alert" className="text-red-500">{error}</p>}{result && <pre role="status" className="max-h-80 overflow-auto whitespace-pre-wrap">{result}</pre>}
    <h4 className="font-medium">{t('services.project.createTitle')}</h4>
    <input aria-label={t('services.project.parent')} className={field} disabled={busy} value={parent} onChange={e=>{setParent(e.target.value);reset();}} placeholder={t('services.project.parentPlaceholder')} />
    <input aria-label={t('services.project.name')} className={field} disabled={busy} value={name} onChange={e=>{setName(e.target.value);reset();}} placeholder={t('services.project.namePlaceholder')} />
    <select aria-label={t('services.project.template')} className={field} disabled={busy} value={template} onChange={e=>{setTemplate(e.target.value);reset();}}>{['basic','rust','node','python'].map(name=><option key={name}>{name}</option>)}</select>
    <input aria-label={t('services.project.templateFile')} className={field} disabled={busy} value={templateFile} onChange={e=>{setTemplateFile(e.target.value);reset();}} placeholder={t('services.project.templateFilePlaceholder')} />
    <textarea aria-label={t('services.project.variables')} className={field} disabled={busy} value={variables} onChange={e=>{setVariables(e.target.value);reset();}} />
    <label className={check}><input type="checkbox" disabled={busy} checked={git} onChange={e=>{setGit(e.target.checked);reset();}} />{t('services.project.git')}</label>
    <label className={check}><input type="checkbox" disabled={busy} checked={vscode} onChange={e=>{setVscode(e.target.checked);reset();}} />{t('services.project.vscode')}</label>
    <button className={button} disabled={busy||!parent||!name} onClick={()=>void run(()=>scaffold(true))}>{t('services.project.preview')}</button>
    {plan && <div className="space-y-2"><p>{plan.destination}</p>{plan.files.map(f=><details key={f.path}><summary>{f.path}</summary><pre className="max-h-60 overflow-auto whitespace-pre-wrap">{f.content}</pre></details>)}{plan.commands.length>0 && <><pre>{plan.commands.join('\n')}</pre><label className={check}><input type="checkbox" disabled={busy} checked={allowCommands} onChange={e=>setAllowCommands(e.target.checked)} />{t('services.project.allowCommands')}</label></>}</div>}
    <button className="btn btn-primary" disabled={busy||!plan||(plan.commands.length>0&&!allowCommands)} onClick={()=>void run(()=>scaffold(false))}>{t('services.project.create')}</button>
    <h4 className="pt-2 font-medium">{t('services.project.remoteTitle')}</h4><p className="text-deepseek-textSecondary">{t('services.project.remoteDescription')}</p>
    <select aria-label={t('services.project.remoteKind')} className={field} disabled={busy} value={kind} onChange={e=>{setKind(e.target.value);setConfirmed(false);}}><option value="http">HTTP</option><option value="ssh">SSH</option></select>
    {kind==='http' ? <textarea aria-label={t('services.project.httpJson')} className={field} rows={5} disabled={busy} value={networkJson} onChange={e=>{setNetworkJson(e.target.value);setConfirmed(false);}} /> : <><textarea aria-label={t('services.project.sshConfig')} className={field} rows={4} disabled={busy} value={sshConfig} onChange={e=>{setSshConfig(e.target.value);setConfirmed(false);}} /><textarea aria-label={t('services.project.sshOperation')} className={field} rows={4} disabled={busy} value={sshOperation} onChange={e=>{setSshOperation(e.target.value);setConfirmed(false);}} /></>}
    <label className={check}><input type="checkbox" disabled={busy} checked={confirmed} onChange={e=>setConfirmed(e.target.checked)} />{t('services.project.confirm')}</label>
    <div className="flex flex-wrap gap-2">
      <button className="btn btn-primary" disabled={busy} onClick={()=>void run(async()=>{
        const id=crypto.randomUUID(); activeJob.current=id; setJob(id);
        try {const response=await command(kind==='http'?{action:'remote_request',id,request:JSON.parse(networkJson),confirmed}:{action:'ssh_operation',id,config:JSON.parse(sshConfig),operation:JSON.parse(sshOperation),confirmed});setResult(JSON.stringify(response,null,2));}
        finally {activeJob.current='';setConfirmed(false);setJob('');}
      })}>{t('services.project.run')}</button>
      <button className={button} disabled={!job} onClick={()=>void command({action:'network_cancel',id:job}).catch(e=>setError(String(e)))}>{t('services.project.cancel')}</button>
    </div>
  </section>;
}
