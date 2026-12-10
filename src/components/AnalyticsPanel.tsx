import React, { useState, useEffect, useCallback } from 'react';
import { BarChart3, TrendingUp, MessageSquare, Zap, AlertTriangle, Mic, Hash, FileUp, Activity, Calendar, ChevronLeft, ChevronRight, X } from 'lucide-react';
import { getAnalyticsSummary, getAnalyticsRange, getAnalyticsEventCounts, getAnalyticsRecentEvents } from '../api';
import CostTracker from './CostTracker';
import { useI18n } from '../hooks/useI18n';

interface DailyStats {
  date: string;
  messages_sent: number;
  conversations_created: number;
  tokens_input: number;
  tokens_output: number;
  tools_executed: number;
  errors: number;
  voice_inputs: number;
  slash_commands: number;
  files_uploaded: number;
}

interface UsageSummary {
  total_days: number;
  total_messages: number;
  total_conversations: number;
  total_tokens_input: number;
  total_tokens_output: number;
  total_tools: number;
  total_errors: number;
  total_voice_inputs: number;
  avg_daily_messages: number;
  avg_daily_tokens: number;
  streak_days: number;
  most_active_day: string;
  most_used_model: string;
}

interface EventTypeCount {
  event_type: string;
  count: number;
}

interface AnalyticsEvent {
  id: string;
  event_type: string;
  timestamp: string;
  properties: Record<string, any>;
  session_id: string | null;
}

const PERIOD_OPTIONS = [7, 30, 90];

const EVENT_KEYS: Record<string, string> = {
  message_sent: 'insights.analytics.messageSent',
  conversation_created: 'insights.analytics.conversationCreated',
  tokens_used: 'insights.analytics.tokensUsed',
  tool_executed: 'insights.analytics.toolExecuted',
  error: 'common.error',
  voice_input: 'chat.voiceInput',
  slash_command: 'insights.analytics.slashCommand',
  file_uploaded: 'insights.analytics.fileUploaded',
};

function MiniBarChart({ data, dataKey, color = "var(--bg-deepseek-accent)" }: { data: DailyStats[]; dataKey: keyof DailyStats; color?: string }) {
  const { t } = useI18n();
  if (data.length === 0) return <div className="h-24 flex items-center justify-center text-xs text-deepseek-textSecondary">{t('insights.analytics.emptyChart')}</div>;
  const values = data.map(d => d[dataKey] as number);
  const max = Math.max(...values, 1);

  return (
    <div className="flex items-end gap-px h-24">
      {data.map((d, i) => {
        const val = d[dataKey] as number;
        const h = Math.max((val / max) * 100, 2);
        return (
          <div key={i} className="flex-1 relative group" style={{ height: '100%' }}>
            <div
              className="absolute bottom-0 w-full rounded-t-sm transition-all"
              style={{ height: `${h}%`, backgroundColor: color, opacity: 0.8 }}
            />
            <div className="absolute bottom-full mb-1 left-1/2 -translate-x-1/2 hidden group-hover:block bg-deepseek-avatar text-deepseek-avatarText text-xs px-2 py-1 rounded whitespace-nowrap z-10">
              {t('insights.chartValue', { date: d.date, value: val })}
            </div>
          </div>
        );
      })}
    </div>
  );
}

const AnalyticsPanel = ({ onClose }: { onClose: () => void }) => {
  const { t, locale } = useI18n();
  const formatNumber = (value: number) => value.toLocaleString(locale, value >= 1000
    ? { notation: 'compact', minimumFractionDigits: 1, maximumFractionDigits: 1 } : undefined);
  const eventLabel = (type: string) => Object.prototype.hasOwnProperty.call(EVENT_KEYS, type) ? t(EVENT_KEYS[type]) : type;
  const [tab, setTab] = useState<'overview' | 'trends' | 'events'>('overview');
  const [period, setPeriod] = useState(30);
  const [summary, setSummary] = useState<UsageSummary | null>(null);
  const [dailyStats, setDailyStats] = useState<DailyStats[]>([]);
  const [eventCounts, setEventCounts] = useState<EventTypeCount[]>([]);
  const [recentEvents, setRecentEvents] = useState<AnalyticsEvent[]>([]);
  const [loading, setLoading] = useState(false);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const end = new Date();
      const start = new Date();
      start.setDate(start.getDate() - period);
      const from = start.toISOString().slice(0, 10);
      const to = end.toISOString().slice(0, 10);

      const [sumRes, rangeRes, countsRes, eventsRes] = await Promise.all([
        getAnalyticsSummary(period),
        getAnalyticsRange(from, to),
        getAnalyticsEventCounts(period),
        getAnalyticsRecentEvents(30),
      ]);

      if (sumRes.success) setSummary(sumRes.summary);
      if (rangeRes.success) setDailyStats(rangeRes.stats || []);
      if (countsRes.success) setEventCounts(countsRes.counts || []);
      if (eventsRes.success) setRecentEvents(eventsRes.events || []);
    } catch (_) {}
    setLoading(false);
  }, [period]);

  useEffect(() => { refresh(); }, [refresh]);

  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [onClose]);

  const statCards = summary ? [
    { label: 'contextUsage.catMessages', value: formatNumber(summary.total_messages), icon: MessageSquare, color: 'text-blue-500' },
    { label: 'customize.conversations', value: formatNumber(summary.total_conversations), icon: BarChart3, color: 'text-green-500' },
    { label: 'insights.inputTokens', value: formatNumber(summary.total_tokens_input), icon: TrendingUp, color: 'text-purple-500' },
    { label: 'insights.outputTokens', value: formatNumber(summary.total_tokens_output), icon: TrendingUp, color: 'text-orange-500' },
    { label: 'insights.analytics.toolCalls', value: formatNumber(summary.total_tools), icon: Zap, color: 'text-yellow-500' },
    { label: 'adminPages.keyPool.errors', value: formatNumber(summary.total_errors), icon: AlertTriangle, color: 'text-red-500' },
    { label: 'insights.analytics.voiceInputs', value: formatNumber(summary.total_voice_inputs ?? 0), icon: Mic, color: 'text-pink-500' },
    { label: 'insights.analytics.streak', value: summary.streak_days.toString(), icon: Activity, color: 'text-cyan-500' },
  ] : [];

  return (
    <div className="fixed inset-0 z-[200] bg-black/40 flex items-center justify-center" onClick={onClose}>
      <div
        className="bg-deepseek-input border border-deepseek-border rounded-2xl shadow-2xl w-[680px] max-h-[85vh] overflow-hidden flex flex-col"
        onClick={e => e.stopPropagation()}
      >
        <div className="flex items-center justify-between px-6 py-4 border-b border-deepseek-border">
          <div className="flex items-center gap-3">
            <BarChart3 size={22} className="text-accent-text" />
            <h2 className="text-lg font-semibold text-deepseek-text">{t('general.showUsage')}</h2>
          </div>
          <div className="flex items-center gap-2">
            {PERIOD_OPTIONS.map(days => (
              <button
                key={days}
                onClick={() => setPeriod(days)}
                className={`btn text-xs ${period === days ? 'btn-primary' : 'btn-secondary'}`}
              >
                {t('adminPages.dashboard.days', { count: days })}
              </button>
            ))}
            <button onClick={refresh} aria-label={t('customize.refresh')} className="ml-2 p-1.5 rounded-md hover:bg-deepseek-hover text-deepseek-textSecondary">
              <Activity size={16} />
            </button>
            <button onClick={onClose} aria-label={t('common.close')} className="p-1.5 rounded-md hover:bg-deepseek-hover text-deepseek-textSecondary">
              <X size={16} />
            </button>
          </div>
        </div>

        <div className="flex border-b border-deepseek-border">
          {(['overview', 'trends', 'events'] as const).map(id => (
            <button
              key={id}
              onClick={() => setTab(id)}
              className={`flex-1 py-2.5 text-sm font-medium transition-colors ${
                tab === id
                  ? 'text-deepseek-text border-b-2 border-accent'
                  : 'text-deepseek-textSecondary hover:text-deepseek-text'
              }`}
            >
              {t(id === 'trends' ? 'adminPages.dashboard.trends' : `insights.analytics.${id}`)}
            </button>
          ))}
        </div>

        <div className="flex-1 overflow-y-auto p-6">
          {loading ? (
            <div className="flex items-center justify-center py-12 text-deepseek-textSecondary">
              <Activity size={20} className="animate-spin mr-2" />{t('common.loading')}
            </div>
          ) : tab === 'overview' ? (
            <div className="space-y-6">
              <CostTracker compact />
              <div className="grid grid-cols-4 gap-3">
                {statCards.map(card => (
                  <div key={card.label} className="bg-deepseek-hover rounded-lg p-3">
                    <div className="flex items-center gap-2 mb-1">
                      <card.icon size={14} className={card.color} />
                      <span className="text-xs text-deepseek-textSecondary">{t(card.label)}</span>
                    </div>
                    <div className="text-xl font-bold text-deepseek-text">{card.value}</div>
                  </div>
                ))}
              </div>

              {summary && (
                <div className="grid grid-cols-2 gap-3">
                  <div className="bg-deepseek-hover rounded-lg p-4">
                    <div className="text-xs text-deepseek-textSecondary mb-1">{t('insights.analytics.dailyMessages')}</div>
                    <div className="text-lg font-semibold text-deepseek-text">{summary.avg_daily_messages.toFixed(1)}</div>
                  </div>
                  <div className="bg-deepseek-hover rounded-lg p-4">
                    <div className="text-xs text-deepseek-textSecondary mb-1">{t('insights.analytics.dailyTokens')}</div>
                    <div className="text-lg font-semibold text-deepseek-text">{formatNumber(Math.round(summary.avg_daily_tokens))}</div>
                  </div>
                  <div className="bg-deepseek-hover rounded-lg p-4">
                    <div className="text-xs text-deepseek-textSecondary mb-1">{t('insights.analytics.activeDay')}</div>
                    <div className="text-lg font-semibold text-deepseek-text">{summary.most_active_day || '-'}</div>
                  </div>
                  <div className="bg-deepseek-hover rounded-lg p-4">
                    <div className="text-xs text-deepseek-textSecondary mb-1">{t('insights.analytics.eventTypes')}</div>
                    <div className="text-lg font-semibold text-deepseek-text">{eventCounts.length}</div>
                  </div>
                </div>
              )}

              {eventCounts.length > 0 && (
                <div>
                  <h3 className="text-sm font-medium text-deepseek-text mb-3">{t('insights.analytics.byType')}</h3>
                  <div className="space-y-2">
                    {eventCounts.map(ec => {
                      const maxCount = eventCounts[0]?.count || 1;
                      const pct = (ec.count / maxCount) * 100;
                      return (
                        <div key={ec.event_type} className="flex items-center gap-3">
                          <span className="text-xs text-deepseek-textSecondary w-20 text-right truncate">
                            {eventLabel(ec.event_type)}
                          </span>
                          <div className="flex-1 h-5 bg-deepseek-btn-hover rounded-full overflow-hidden">
                            <div
                              className="h-full bg-accent rounded-full transition-all"
                              style={{ width: `${pct}%` }}
                            />
                          </div>
                          <span className="text-xs text-deepseek-textSecondary w-12 text-right">{ec.count}</span>
                        </div>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>
          ) : tab === 'trends' ? (
            <div className="space-y-6">
              <div>
                <h3 className="text-sm font-medium text-deepseek-text mb-2">{t('insights.analytics.messageTrend')}</h3>
                <MiniBarChart data={dailyStats} dataKey="messages_sent" color="#3b82f6" />
              </div>
              <div>
                <h3 className="text-sm font-medium text-deepseek-text mb-2">{t('insights.analytics.tokenTrend')}</h3>
                <MiniBarChart data={dailyStats} dataKey="tokens_output" color="var(--bg-deepseek-accent)" />
              </div>
              <div>
                <h3 className="text-sm font-medium text-deepseek-text mb-2">{t('insights.analytics.toolTrend')}</h3>
                <MiniBarChart data={dailyStats} dataKey="tools_executed" color="#10b981" />
              </div>
              <div>
                <h3 className="text-sm font-medium text-deepseek-text mb-2">{t('insights.analytics.errorTrend')}</h3>
                <MiniBarChart data={dailyStats} dataKey="errors" color="#ef4444" />
              </div>
            </div>
          ) : (
            <div className="space-y-1">
              {recentEvents.length === 0 ? (
                <div className="text-center py-8 text-deepseek-textSecondary text-sm">{t('insights.analytics.emptyEvents')}</div>
              ) : (
                recentEvents.map(ev => {
                  const colorMap: Record<string, string> = {
                    message_sent: 'bg-blue-100 text-blue-700 dark:bg-blue-900 dark:text-blue-300',
                    conversation_created: 'bg-green-100 text-green-700 dark:bg-green-900 dark:text-green-300',
                    tokens_used: 'bg-purple-100 text-purple-700 dark:bg-purple-900 dark:text-purple-300',
                    tool_executed: 'bg-yellow-100 text-yellow-700 dark:bg-yellow-900 dark:text-yellow-300',
                    error: 'bg-red-100 text-red-700 dark:bg-red-900 dark:text-red-300',
                    voice_input: 'bg-pink-100 text-pink-700 dark:bg-pink-900 dark:text-pink-300',
                    slash_command: 'bg-indigo-100 text-indigo-700 dark:bg-indigo-900 dark:text-indigo-300',
                    file_uploaded: 'bg-cyan-100 text-cyan-700 dark:bg-cyan-900 dark:text-cyan-300',
                  };
                  return (
                    <div key={ev.id} className="flex items-center gap-3 py-2 px-3 rounded-lg hover:bg-deepseek-hover">
                      <span className={`text-xs px-2 py-0.5 rounded-full ${colorMap[ev.event_type] || 'bg-deepseek-hover text-deepseek-textSecondary'}`}>
                        {eventLabel(ev.event_type)}
                      </span>
                      <span className="text-xs text-deepseek-textSecondary flex-1 truncate">
                        {ev.properties && Object.keys(ev.properties).length > 0
                          ? Object.entries(ev.properties).map(([k, v]) => `${k}=${v}`).join(', ')
                          : '-'}
                      </span>
                      <span className="text-xs text-deepseek-textSecondary/60 whitespace-nowrap">
                        {ev.timestamp.replace('T', ' ').slice(0, 19)}
                      </span>
                    </div>
                  );
                })
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
};

export default AnalyticsPanel;
