import type { RequestSnapshot } from './model';
import { useI18n } from '../../hooks/useI18n';

/** Local time with milliseconds, or null when the value is missing. */
export function timestamp(value?: number | null): string | null {
  if (value == null || !Number.isFinite(value)) return null;
  const date = new Date(value);
  const pad = (number: number, length = 2) => String(number).padStart(length, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${pad(date.getMilliseconds(), 3)}`;
}
const statusKey: Record<string, string> = { completed: 'trace.statusCompleted', done: 'trace.statusCompleted', running: 'trace.statusRunning', error: 'trace.statusFailed', interrupted: 'trace.statusInterrupted' };

export default function RequestMetrics({ request: r, status, timingOnly = false, summaryOnly = false, onSelectRequest }: {
  request: RequestSnapshot; status: string; timingOnly?: boolean; summaryOnly?: boolean; onSelectRequest?: (id: string) => void;
}) {
  const { t } = useI18n();
  const missing = t('trace.notRecorded');
  const tokens = (value?: number | null) => value == null ? missing : `${value.toLocaleString()} tok`;
  const seconds = (value?: number | null) => value == null ? missing : `${(value / 1000).toFixed(2)} s`;
  const row = (label: string, value: React.ReactNode) => <><dt className="text-deepseek-textSecondary">{label}</dt><dd className="min-w-0 break-words">{value}</dd></>;
  const effectiveStatus = r.status === 'running' && status === 'interrupted' ? status : r.status || status;
  const usage = r.normalizedUsage;
  const requestLabel = t('trace.requestNumber', { n: r.number });
  return <>
    {!timingOnly && <dl className="mb-4 grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-xs">
      {row(t('trace.source'), onSelectRequest ? <button type="button" className="text-left hover:underline" onClick={() => onSelectRequest(r.id)}>{requestLabel} ›</button> : requestLabel)}
      {row(t('trace.status'), statusKey[effectiveStatus] ? t(statusKey[effectiveStatus]) : effectiveStatus)}
      {row(t('trace.tokens'), tokens(usage?.output))}
      {row(t('trace.reasoning'), tokens(r.reasoningTokens))}
      {row(t('trace.contentTokens'), tokens(r.contentTokens))}
      {row(t('trace.inputWithCache'), tokens(r.inputTokens))}
      {row(t('trace.totalTokens'), tokens(r.totalTokens))}
      {usage?.cache_read != null && row(t('trace.cacheRead'), tokens(usage.cache_read))}
      {usage?.cache_write != null && row(t('trace.cacheWrite'), tokens(usage.cache_write))}
      {row(t('trace.model'), r.responseModel || r.model)}
      {r.providerId && row(t('trace.provider'), r.providerId)}
      {r.finishReason && row(t('trace.finishReason'), r.finishReason)}
      {r.effort && row(t('trace.effort'), r.effort)}
      {r.maxOutputTokens != null && row(t('trace.maxOutput'), tokens(r.maxOutputTokens))}
      {r.error && row(t('trace.error'), <span className="text-danger">{r.error}</span>)}
    </dl>}
    {!summaryOnly && <section className="mb-4" aria-label={t('trace.requestTiming')}>
      <h4 className="mb-2 text-xs font-medium">{t('trace.requestTiming')}</h4>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-xs">
        {row(t('trace.started'), timestamp(r.startedAt) ?? missing)}
        {row(t('trace.firstToken'), timestamp(r.firstTokenAt) ?? missing)}
        {row(t('trace.ended'), timestamp(r.endedAt) ?? missing)}
        {row(t('trace.totalDuration'), seconds(r.totalDurationMs))}
        {row(t('trace.ttft'), r.ttftMs == null ? missing : `${r.ttftMs} ms`)}
        {row(t('trace.generation'), seconds(r.generationMs))}
        {row(t('trace.throughput'), r.throughputTokensPerSecond == null ? missing : `${r.throughputTokensPerSecond.toFixed(1)} tok/s`)}
        {r.timingSource && row(t('trace.timingSource'), r.timingSource === 'engine_monotonic' ? t('trace.engineMonotonic') : r.timingSource)}
      </dl>
    </section>}
  </>;
}
