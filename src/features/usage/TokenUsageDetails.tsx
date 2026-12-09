import React from 'react';
import { Database } from 'lucide-react';
import { aggregateUsage } from './model';
import { useChatStore } from '../../stores/useChatStore';
import { useI18n } from '../../hooks/useI18n';

export function UsageRow({ label, children }: { label: string; children: React.ReactNode }) {
  return <div className="flex justify-between items-baseline gap-5 py-1.5"><span className="text-deepseek-textSecondary">{label}</span><span className="text-right tabular-nums break-words min-w-0">{children}</span></div>;
}
export default function TokenUsageDetails({ usage, showModels = false }: { usage: ReturnType<typeof aggregateUsage>; showModels?: boolean }) {
  const { t } = useI18n();
  const providers = useChatStore(state => state.providersCache);
  const models = [...new Set(usage.requests.map(request => {
    const providerName = request.providerName?.trim()
      || providers.find(provider => provider.id === request.providerId)?.name.trim()
      || t('chatChrome.unknownProvider');
    return `${providerName} / ${request.responseModel || request.model || t('chatChrome.unknownModel')}`;
  }))];
  const token = (value: number | null) => value != null ? `${value.toLocaleString()} tok` : t('chatChrome.unavailable');
  return <>
    <div className="flex items-center justify-between gap-4 border-b border-deepseek-border pb-3 mb-2 font-medium"><span className="flex items-center gap-2"><Database size={18} />{t(showModels ? 'chatChrome.turnUsage' : 'chatChrome.tokenUsage')}</span><span>{token(usage.total)}</span></div>
    {showModels && <UsageRow label={t('chatChrome.providerModel')}>{models.join(', ') || t('chatChrome.unavailable')}</UsageRow>}
    <UsageRow label={t('chatChrome.cacheHit')}>{usage.cacheHit == null ? t('chatChrome.unavailable') : `${+usage.cacheHit.toFixed(1)}%`}</UsageRow>
    <UsageRow label={t('chatChrome.uncachedInput')}>{token(usage.uncachedInput)}</UsageRow>
    <UsageRow label={t('chatChrome.cachedInput')}>{token(usage.cachedInput)}</UsageRow>
    <UsageRow label={t('chatChrome.cacheWrite')}>{token(usage.cacheWrite)}</UsageRow>
    <UsageRow label={t('chatChrome.output')}>{token(usage.output)}</UsageRow>
    {!usage.available && <p className="mt-2 text-xs text-deepseek-textSecondary">{t('chatChrome.usageNotReported')}</p>}
    {usage.available && usage.measuredRequests < usage.requests.length && <p className="mt-2 text-xs text-deepseek-textSecondary">{t('chatChrome.usagePartial', { measured: usage.measuredRequests, total: usage.requests.length })}</p>}
  </>;
}
