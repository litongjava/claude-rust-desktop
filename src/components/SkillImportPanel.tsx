import { useState } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { useI18n } from '../hooks/useI18n';

export default function SkillImportPanel() {
  const { t } = useI18n();
  const [source, setSource] = useState(''); const [previewed, setPreviewed] = useState(false);
  const [report, setReport] = useState(''); const [error, setError] = useState(''); const [busy, setBusy] = useState(false);
  const run = async (preview: boolean) => {
    setBusy(true); setError(''); setPreviewed(false);
    try {
      const result = await invoke('peripheral_command', {request:{action:'skill_import_legacy',source,preview}});
      setReport(JSON.stringify(result,null,2)); setPreviewed(preview);
    } catch (e) { setError(String(e)); } finally { setBusy(false); }
  };
  return <section className="space-y-3 text-[13px]">
    <p className="text-deepseek-textSecondary">{t('services.skillImport.description')}</p>
    <input aria-label={t('services.skillImport.source')} className="field-control w-full" disabled={busy} value={source} onChange={e=>{setSource(e.target.value);setPreviewed(false);setReport('');}} placeholder={t('services.skillImport.placeholder')} />
    <div className="flex flex-wrap gap-2">
      <button className="btn btn-secondary" disabled={busy||!source} onClick={()=>void run(true)}>{t('services.skillImport.preview')}</button>
      <button className="btn btn-primary" disabled={busy||!previewed} onClick={()=>void run(false)}>{t('services.skillImport.import')}</button>
    </div>
    {error&&<p role="alert" className="text-red-500">{error}</p>}{report&&<pre role="status" className="max-h-80 overflow-auto whitespace-pre-wrap">{report}</pre>}
  </section>;
}
