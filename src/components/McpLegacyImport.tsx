import { useState } from 'react';
import { mcpApi, type McpImportReport as Report } from '../api/mcp';
import { useI18n } from '../hooks/useI18n';

export default function McpLegacyImport({ onImported }: { onImported: () => Promise<void> }) {
  const { t } = useI18n();
  const [source, setSource] = useState('');
  const [report, setReport] = useState<Report | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const run = async (preview: boolean) => {
    setBusy(true); setError(''); setReport(null);
    try {
      const result = await mcpApi.importLegacy(source, preview);
      setReport(result);
      if (!preview) await onImported();
    } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };
  const counts = report && { added: report.imported.length, skipped: report.skipped.length };
  return <section className="space-y-3 rounded-xl border border-deepseek-border p-4">
    <div>
      <h3 className="text-[14px] font-medium text-deepseek-text">{t('mcpPage.importTitle')}</h3>
      <p className="mt-1 text-[12px] leading-[18px] text-deepseek-textSecondary">{t('mcpPage.importHint')}</p>
    </div>
    <div className="flex flex-wrap gap-2">
      <input aria-label={t('mcpPage.importPath')} placeholder="/path/to/settings.json" className="field-control min-w-0 flex-1 font-mono" value={source} disabled={busy}
        onChange={e => { setSource(e.target.value); setReport(null); setError(''); }} />
      <button className="btn btn-secondary" disabled={busy || !source.trim()} onClick={() => void run(true)}>{t('mcpPage.importPreview')}</button>
      <button className="btn btn-primary" disabled={busy || !report?.preview || report.imported.length === 0} onClick={() => void run(false)}>{t('mcpPage.importConfirm')}</button>
    </div>
    {report && counts && <div role="status" className="space-y-1 text-[13px] text-deepseek-textSecondary">
      <p>{t(report.preview ? 'mcpPage.importPreviewResult' : 'mcpPage.importDone', counts)}</p>
      {report.imported.length > 0 && <p className="font-mono">{report.imported.join(', ')}</p>}
      {report.backup && <p>{t('mcpPage.importBackup', { path: report.backup })}</p>}
    </div>}
    {error && <p role="alert" className="text-[13px] text-danger">{error}</p>}
  </section>;
}
