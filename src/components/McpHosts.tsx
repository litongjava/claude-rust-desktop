import { useState } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { useI18n } from '../hooks/useI18n';
interface Host {id:string;pid:number;servers:string[]}
export default function McpHosts() {
  const { t } = useI18n();
  const [hosts,setHosts]=useState<Host[]>([]); const [busy,setBusy]=useState(false); const [message,setMessage]=useState('');
  const refresh=async()=>setHosts(await invoke<Host[]>('peripheral_command',{request:{action:'mcp_hosts'}}));
  return <section className="space-y-2 text-[13px]"><p className="text-deepseek-textSecondary">{t('services.mcpHosts.description')}</p>
    <button disabled={busy} className="btn btn-secondary" onClick={()=>void refresh().catch(e=>setMessage(String(e)))}>{t('services.mcpHosts.refresh')}</button>
    {hosts.filter(h=>h.servers.length>0).map(h=><article key={h.id} className="space-y-2"><p>{t('services.mcpHosts.process', { pid: h.pid, id: h.id })}</p><div className="flex flex-wrap gap-2">{h.servers.map(server=><button key={server} disabled={busy} className="btn btn-secondary" onClick={async()=>{setBusy(true);try{await invoke('peripheral_command',{request:{action:'mcp_restart',server,host:h.id}});setMessage(t('services.mcpHosts.restarted', { server }));await refresh();}catch(e){setMessage(String(e));}finally{setBusy(false);}}}>{t('services.mcpHosts.restart', { server })}</button>)}</div></article>)}
    {message&&<p role="status">{message}</p>}
  </section>;
}
