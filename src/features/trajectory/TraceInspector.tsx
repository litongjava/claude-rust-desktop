import { useState } from 'react';
import { X } from 'lucide-react';
import MarkdownRenderer from '../../components/MarkdownRenderer';
import CopyButton from './CopyButton';
import ToolOutput from './ToolOutput';
import AssistantResponse from './AssistantResponse';
import RequestMetrics from './RequestMetrics';
import { elapsedMs, rawText, requestSystemPrompt, toolOutput, type TraceRecord } from './model';
import { useI18n } from '../../hooks/useI18n';

type Tab = 'Summary' | 'Payload' | 'Result' | 'Schema' | 'Timing' | 'System Prompt' | 'Tools' | 'Request' | 'Preview' | 'Raw';
const tabKey: Record<Tab, string> = {
  Summary: 'trace.tabSummary', Payload: 'trace.tabPayload', Result: 'trace.tabResult', Schema: 'trace.tabSchema', Timing: 'trace.tabTiming',
  'System Prompt': 'trace.tabSystemPrompt', Tools: 'trace.tabTools', Request: 'trace.tabRequest', Preview: 'trace.tabPreview', Raw: 'trace.tabRaw',
};
/** Labels for the record statuses the trace model produces. */
const statusKey: Record<string, string> = {
  done: 'trace.statusCompleted', completed: 'trace.statusCompleted', running: 'trace.statusRunning', error: 'trace.statusFailed',
  interrupted: 'trace.statusInterrupted', recorded: 'trace.recorded', '未记录结果': 'trace.notRecordedResult', '未保存': 'trace.notSaved', '未记录': 'trace.notRecorded',
};
export const roleKey = (role: string) => role === 'tool' ? 'trace.roleTool' : role === 'system' ? 'trace.roleSystem' : role === 'user' ? 'trace.roleUser' : 'trace.roleAssistant';

export default function TraceInspector({ record: r, onClose, onSelectRequest }: { record: TraceRecord; onClose: () => void; onSelectRequest?: (id: string) => void }) {
  const { t } = useI18n();
  const tabs: Tab[] = r.role === 'tool' ? ['Summary', 'Payload', 'Result', 'Schema', 'Timing']
    : r.role === 'system' ? ['System Prompt', 'Tools', ...(r.request ? ['Request' as const] : [])] : ['Summary', 'Preview', 'Raw'];
  const [chosen, setChosen] = useState<Tab>(tabs[0]);
  const tab = tabs.includes(chosen) ? chosen : tabs[0];
  const missing = t('trace.notRecorded');
  const duration = elapsedMs(r);
  const result = r.role === 'tool' ? toolOutput({ name: r.title, result: r.result }) : r.result;
  const details = (label: string, value: unknown, copyLabel = t('trace.copyContent')) => <section className="mb-4">
    <div className="mb-2 flex items-center justify-between text-deepseek-textSecondary"><span>{label}</span>{value != null && <CopyButton text={rawText(value)} label={copyLabel} />}</div>
    <pre className="overflow-auto whitespace-pre-wrap break-words font-mono text-xs leading-relaxed">{value == null ? missing : rawText(value) || t('trace.empty')}</pre>
  </section>;
  const output = <section className="mb-4"><div className="mb-2 flex items-center justify-between text-deepseek-textSecondary"><span>{t('trace.tabResult')}</span>{r.result != null && <CopyButton text={rawText(result)} label={t('trace.copyOutput')} />}</div><ToolOutput name={r.title} result={r.result} empty={r.result == null ? missing : t('trace.noOutput')} /></section>;
  const timing = <dl className="mb-4 grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-xs">
    <dt>{t('trace.started')}</dt><dd>{r.startedAt != null ? new Date(r.startedAt).toLocaleString() : missing}</dd>
    <dt>{t('trace.duration')}</dt><dd>{duration != null ? `${duration} ms` : missing}</dd>
    <dt>{t('trace.source')}</dt><dd>{r.durationMs != null ? t('trace.engineTime') : r.startedAt != null ? t(r.role === 'system' ? 'trace.engineTime' : 'trace.localTime') : missing}</dd>
  </dl>;
  const requestRef = r.request ? t('trace.requestRef', { n: r.request.number, model: r.request.model }) : null;
  const preview = r.blocks ? <AssistantResponse blocks={r.blocks} streaming={r.status === 'running'} /> : <div className="min-w-0 break-words"><MarkdownRenderer content={r.text || ''} isStreaming={r.status === 'running'} /></div>;
  return <aside className="flex min-h-0 max-h-[60%] w-full shrink-0 flex-col border-t border-deepseek-border lg:max-h-none lg:w-[42%] lg:border-l lg:border-t-0" aria-label={t('trace.details')}>
    <div className="flex items-center gap-2 border-b border-deepseek-border px-3 py-2 text-xs"><b>{t(roleKey(r.role))}</b><span className="text-deepseek-textSecondary">{t('trace.turnStep', { turn: r.turn, step: r.step })}</span><button type="button" aria-label={t('trace.closeDetails')} className="ml-auto" onClick={onClose}><X size={16} /></button></div>
    <div className="flex overflow-x-auto border-b border-deepseek-border" role="tablist">{tabs.map(id => <button type="button" key={id} role="tab" aria-selected={tab === id} onClick={() => setChosen(id)} className={`whitespace-nowrap px-3 py-2 text-xs ${tab === id ? 'border-b-2 border-accent text-accent' : 'text-deepseek-textSecondary'}`}>{t(tabKey[id])}</button>)}</div>
    <div className="min-h-0 flex-1 overflow-auto p-3 text-sm" role="tabpanel">
      {tab === 'Summary' && <>
        {r.request && r.role === 'assistant' ? <RequestMetrics request={r.request} status={r.status} summaryOnly onSelectRequest={onSelectRequest} /> : <dl className="mb-4 grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-xs"><dt>{t('trace.status')}</dt><dd>{statusKey[r.status] ? t(statusKey[r.status]) : r.status}</dd><dt>{t('trace.source')}</dt><dd>{requestRef ?? missing}</dd></dl>}
        {r.role === 'tool' ? <><h4 className="mb-2 text-xs font-medium [overflow-wrap:anywhere]">{r.displayTitle || r.title}</h4>{details(t('trace.tabPayload'), r.input)}{output}</> : <><h4 className="mb-2 text-xs font-medium">{t('trace.tabPreview')}</h4>{preview}<div className="my-4 border-t border-deepseek-border" />{r.request ? <RequestMetrics request={r.request} status={r.status} timingOnly /> : timing}</>}
      </>}
      {tab === 'Preview' && preview}
      {tab === 'Raw' && (r.blocks ? <AssistantResponse blocks={r.blocks} raw /> : details(t('trace.tabRaw'), r.text))}
      {tab === 'Payload' && details(t('trace.tabPayload'), r.input, t('trace.copyArgs'))}
      {tab === 'Result' && output}
      {tab === 'Schema' && details(t('trace.tabSchema'), r.schema, t('trace.copySchema'))}
      {tab === 'Timing' && timing}
      {tab === 'System Prompt' && <>
        <p className="mb-3 text-xs text-deepseek-textSecondary">{r.request ? `${requestRef} · ${t(r.request.persisted === false ? 'trace.persistFailed' : 'trace.sqliteRecord')}` : t(r.text ? 'trace.systemNoSnapshot' : 'trace.systemUnrecoverable')}</p>
        {details(t('trace.tabSystemPrompt'), r.request ? requestSystemPrompt(r.request) || t('trace.noSystemPrompt') : r.text || undefined)}
      </>}
      {tab === 'Tools' && details(t('trace.tabTools'), r.request?.tools, t('trace.copyTools'))}
      {tab === 'Request' && r.request && <><RequestMetrics request={r.request} status={r.status} />{details(t('trace.requestId'), r.request.id)}{details(t('trace.responseId'), r.request.responseId)}{details(t('trace.providerUsage'), r.request.usage)}{details(t('trace.recordedRequest'), r.request)}</>}
    </div>
  </aside>;
}
