import { useState } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { useI18n } from '../hooks/useI18n';

export default function PeripheralDiagnostics() {
  const { t } = useI18n();
  const [concurrency,setConcurrency]=useState(4); const [iterations,setIterations]=useState(10);
  const [url,setUrl]=useState(''); const [busy,setBusy]=useState(false); const [error,setError]=useState(''); const [result,setResult]=useState('');
  const run=async(request:Record<string,unknown>)=>{setBusy(true);setError('');setResult('');try{setResult(JSON.stringify(await invoke('peripheral_command',{request}),null,2));}catch(e){setError(String(e));}finally{setBusy(false);}};
  const valid = Number.isInteger(concurrency)&&Number.isInteger(iterations)&&concurrency>=1&&concurrency<=64&&iterations>=1&&iterations<=1000&&concurrency*iterations<=10000;
  const row = 'grid gap-1 text-deepseek-textSecondary sm:grid-cols-[12rem_1fr] sm:items-center';
  return <section className="space-y-3 text-[13px]">
    <p className="text-deepseek-textSecondary">{t('services.diagnostics.description')}</p>
    <label className={row}>{t('services.diagnostics.concurrency')}<input type="number" min="1" max="64" value={concurrency} onChange={e=>setConcurrency(Number(e.target.value))} className="field-control w-28" /></label>
    <label className={row}>{t('services.diagnostics.iterations')}<input type="number" min="1" max="1000" value={iterations} onChange={e=>setIterations(Number(e.target.value))} className="field-control w-28" /></label>
    <button disabled={busy||!valid} className="btn btn-secondary" onClick={()=>void run({action:'diagnostics',concurrency,iterations})}>{t('services.diagnostics.run')}</button>
    <input aria-label={t('services.diagnostics.manifest')} value={url} onChange={e=>setUrl(e.target.value)} className="field-control w-full" placeholder={t('services.diagnostics.manifestPlaceholder')} />
    <button disabled={busy||!url} className="btn btn-secondary" onClick={()=>void run({action:'update_check',url})}>{t('services.diagnostics.check')}</button>
    <p className="text-xs text-deepseek-textSecondary">{t('services.diagnostics.checkHelp')}</p>
    {error&&<p role="alert" className="text-red-500">{error}</p>}{result&&<pre role="status" className="whitespace-pre-wrap text-xs">{result}</pre>}
  </section>;
}
