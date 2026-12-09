import React, { useMemo, useState } from 'react';
import { Database, Gauge, ChevronDown } from 'lucide-react';
import { aggregateUsage, contextBreakdown, formatDuration, formatTokens, sessionStatistics } from './model';
import UsagePopover from './UsagePopover';
import TokenUsageDetails, { UsageRow } from './TokenUsageDetails';
import { useI18n } from '../../hooks/useI18n';

const categoryKey: Record<string, string> = {
  Messages: 'contextUsage.catMessages', 'MCP tools': 'contextUsage.catMcpTools', 'System tools': 'contextUsage.catSystemTools',
  'System prompt': 'contextUsage.catSystemPrompt', Skills: 'contextUsage.catSkills',
};
function ContextDetails({ context }: { context: ReturnType<typeof contextBreakdown> }) {
  const { t } = useI18n();
  const [details, setDetails] = useState(false);
  const [toolsExpanded, setToolsExpanded] = useState(false);
  const percent = (tokens: number) => context.limit ? `${(tokens / context.limit * 100).toFixed(1)}%` : '—';
  return <>
    <div className="flex items-center justify-between gap-3 mb-3 font-medium"><span>{t('contextUsage.contextWindow')}</span><span className="text-deepseek-textSecondary">{formatTokens(context.used)} / {context.limit ? formatTokens(context.limit) : t('contextUsage.unknown')}{context.percent != null && ` (${Math.round(context.percent)}%)`}</span></div>
    <div className="flex h-1.5 overflow-hidden rounded-full bg-deepseek-hover mb-3" aria-hidden="true">{context.rows.map(row => <span key={row.label} className="shrink-0" style={{ backgroundColor: row.color, width: `${row.tokens / Math.max(context.used, context.limit || 0, 1) * 100}%` }} />)}{context.buffer != null && <span className="shrink-0 bg-stone-400" style={{ width: `${context.buffer / Math.max(context.used, context.limit || 0, 1) * 100}%` }} />}</div>
    {context.rows.map(row => <div key={row.label} className="flex gap-2 items-center py-1"><span className="h-3 w-3 shrink-0 rounded-sm" style={{ backgroundColor: row.color }} /><span className="flex-1">{categoryKey[row.label] ? t(categoryKey[row.label]) : row.label}</span><span className="text-deepseek-textSecondary tabular-nums">{formatTokens(row.tokens)}</span><span className="w-14 text-right tabular-nums">{percent(row.tokens)}</span></div>)}
    <div className="flex gap-2 items-center py-1"><span className="h-3 w-3 rounded-sm bg-stone-400" /><span className="flex-1">{t('contextUsage.autocompactBuffer')}</span><span className="text-deepseek-textSecondary">{context.buffer == null ? t('contextUsage.unknown') : formatTokens(context.buffer)}</span><span className="w-14 text-right">{context.buffer == null ? '—' : percent(context.buffer)}</span></div>
    <div className="flex gap-2 items-center py-1"><span className="h-3 w-3 rounded-sm bg-deepseek-hover" /><span className="flex-1">{t('contextUsage.freeSpace')}</span><span className="text-deepseek-textSecondary">{context.free == null ? t('contextUsage.unknown') : formatTokens(context.free)}</span><span className="w-14 text-right">{context.free == null ? '—' : percent(context.free)}</span></div>
    <p className="text-xs leading-relaxed text-deepseek-textSecondary mt-3">{t(context.estimated ? 'contextUsage.estimated' : 'contextUsage.measured')}</p>
    <button type="button" className="flex gap-2 items-center w-full py-3 text-deepseek-textSecondary" aria-expanded={toolsExpanded} onClick={() => setToolsExpanded(!toolsExpanded)}><ChevronDown size={15} className={toolsExpanded ? '' : '-rotate-90'} />{t('contextUsage.tools')}<span className="ml-auto">{context.tools.length}</span></button>
    {toolsExpanded && <div className="max-h-44 overflow-auto border-t border-deepseek-border">{context.tools.length ? context.tools.map((tool, i) => <UsageRow key={`${tool.name}:${i}`} label={tool.name}>{t('contextUsage.toolEstimate', { tokens: formatTokens(tool.tokens) })}</UsageRow>) : <p className="py-2 text-xs text-deepseek-textSecondary">{t('contextUsage.noToolSchemas')}</p>}</div>}
    <div className="border-t border-deepseek-border pt-3"><button type="button" onClick={() => setDetails(!details)} aria-expanded={details} className="border border-deepseek-border rounded-md px-2 py-1 hover:bg-deepseek-hover">{t(details ? 'contextUsage.hideBreakdown' : 'contextUsage.showBreakdown')}</button></div>
    {details && <div className="mt-3 space-y-3 text-xs">
      <p className="text-deepseek-textSecondary">{t('contextUsage.estimateNote')}</p>
      <UsageRow label={t('contextUsage.model')}>{context.latest?.responseModel || context.latest?.model || t('contextUsage.unavailable')}</UsageRow>
      <UsageRow label={t('contextUsage.request')}>{context.latest?.number ?? t('contextUsage.unavailable')}</UsageRow>
      <UsageRow label={t('contextUsage.completionReserve')}>{context.buffer == null ? t('contextUsage.notReported') : t('contextUsage.reserveValue', { tokens: context.buffer.toLocaleString() })}</UsageRow>
      <details><summary className="cursor-pointer">{t('contextUsage.systemPrompt')}</summary><pre className="mt-2 max-h-64 overflow-auto whitespace-pre-wrap break-words font-sans">{context.system || t('contextUsage.noSystemPrompt')}</pre></details>
      <details><summary className="cursor-pointer">{t('contextUsage.toolSchemas', { n: context.tools.length })}</summary><pre className="mt-2 max-h-64 overflow-auto whitespace-pre-wrap break-words">{JSON.stringify(context.latest?.tools || [], null, 2)}</pre></details>
    </div>}
  </>;
}
export default function SessionUsageBar({ messages, contextLimit }: { messages: any[]; contextLimit?: number | null }) {
  const { t } = useI18n();
  const usage = useMemo(() => aggregateUsage(messages), [messages]);
  const stats = useMemo(() => sessionStatistics(messages), [messages]);
  const context = useMemo(() => contextBreakdown(messages, contextLimit), [messages, contextLimit]);
  const pct = Math.min(100, Math.max(0, context.percent || 0));
  return <div className="flex flex-wrap items-center justify-center gap-x-3 gap-y-0.5 py-1.5 text-[12px] sm:text-[13px] pointer-events-auto" aria-label={t('chatChrome.sessionUsage')}>
    <UsagePopover label={t('chatChrome.sessionStats')} trigger={<><Gauge size={16} /><span>{t('chatChrome.turnsSteps', { turns: stats.turns, steps: stats.steps })}{stats.tps != null && ` · ${Math.round(stats.tps)} tok/s`}</span></>}>
      <div className="flex gap-2 items-center font-medium border-b border-deepseek-border pb-3 mb-2"><Gauge size={18} />{t('chatChrome.sessionStats')}</div>
      <UsageRow label={t('chatChrome.llmTime')}>{formatDuration(stats.llmMs)}</UsageRow><UsageRow label={t('chatChrome.toolTime')}>{formatDuration(stats.toolMs)}</UsageRow>
      <UsageRow label={t('chatChrome.ttft')}>{formatDuration(stats.ttftMs)}</UsageRow><UsageRow label={t('chatChrome.tps')}>{stats.tps == null ? t('chatChrome.unavailable') : `${Math.round(stats.tps)} tok/s`}</UsageRow>
      <p className="mt-2 text-xs text-deepseek-textSecondary">{t('chatChrome.statsNote')}</p>
    </UsagePopover>
    <UsagePopover label={t('chatChrome.tokenUsage')} trigger={<><Database size={16} /><span>{usage.total != null ? `${formatTokens(usage.total)} tok` : `${t('chatChrome.usage')} —`}{usage.cacheHit != null && ` · ${t('chatChrome.cacheHit')} ${+usage.cacheHit.toFixed(1)}%`}</span></>}><TokenUsageDetails usage={usage} /></UsagePopover>
    <UsagePopover label={t('chatChrome.contextWindow')} trigger={<><svg width="17" height="17" viewBox="0 0 20 20" aria-hidden="true"><circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" strokeWidth="2.5" opacity=".2" /><circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" strokeWidth="2.5" strokeDasharray={`${pct * .47124} 47.124`} transform="rotate(-90 10 10)" strokeLinecap="round" /></svg><span>{context.percent == null ? t('contextUsage.contextShort') : `${Math.round(context.percent)}%`}</span></>}><ContextDetails context={context} /></UsagePopover>
  </div>;
}
