import React, { useState, useEffect, useCallback } from 'react';
import { Coins, TrendingUp, BarChart3, ChevronDown, ChevronUp, AlertTriangle, Settings, Save } from 'lucide-react';
import { startVisiblePolling } from '../hooks/useVisiblePolling';
import { useI18n } from '../hooks/useI18n';

interface CostSummary {
  total_input_tokens: number;
  total_output_tokens: number;
  total_tokens: number;
  estimated_total_cost: number;
  model_breakdown: Record<string, { input_tokens: number; output_tokens: number; total_tokens: number }>;
}

interface UsageStats {
  daily_usage: number;
  monthly_usage: number;
  daily_budget: number | null;
  monthly_budget: number | null;
  daily_percent: number | null;
  monthly_percent: number | null;
}

interface DailyRecord {
  date: string;
  total_tokens: number;
  total_cost: number;
}

interface DashboardData {
  total_tokens: number;
  total_cost: number;
  session_count: number;
  model_breakdown: Record<string, { total_tokens: number; total_cost: number; session_count: number }>;
  daily_trend: DailyRecord[];
  usage_stats: UsageStats;
}

interface CostTrackerProps {
  conversationId?: string;
  compact?: boolean;
  apiBase?: string;
}

export default function CostTracker({ conversationId, compact = false, apiBase = '/api' }: CostTrackerProps) {
  const { t, locale } = useI18n();
  const [summary, setSummary] = useState<CostSummary | null>(null);
  const [dashboard, setDashboard] = useState<DashboardData | null>(null);
  const [usageStats, setUsageStats] = useState<UsageStats | null>(null);
  const [loading, setLoading] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [showSettings, setShowSettings] = useState(false);
  const [dailyBudget, setDailyBudget] = useState('');
  const [monthlyBudget, setMonthlyBudget] = useState('');
  const [trendDays, setTrendDays] = useState<7 | 30>(7);
  const { daily_percent, monthly_percent } = dashboard?.usage_stats ?? {};
  const budgetWarning = daily_percent != null && daily_percent >= 80
    ? t('insights.cost.dailyWarning', { percent: daily_percent })
    : monthly_percent != null && monthly_percent >= 80
      ? t('insights.cost.monthlyWarning', { percent: monthly_percent }) : null;

  const fetchDashboard = useCallback(async () => {
    try {
      const res = await fetch(`${apiBase}/costs/dashboard`);
      if (res.ok) {
        const data = await res.json();
        setDashboard(data);
        setUsageStats(data.usage_stats);
        if (data.usage_stats.daily_budget) {
          setDailyBudget(String(data.usage_stats.daily_budget));
        }
        if (data.usage_stats.monthly_budget) {
          setMonthlyBudget(String(data.usage_stats.monthly_budget));
        }
      }
    } catch (e) {
      console.error('Failed to load dashboard:', e);
    }
  }, [apiBase]);

  const fetchUsage = useCallback(async () => {
    try {
      const res = await fetch(`${apiBase}/costs/usage`);
      if (res.ok) {
        const data = await res.json();
        setUsageStats(data);
      }
    } catch (e) {
      console.error('Failed to load usage:', e);
    }
  }, [apiBase]);

  useEffect(() => {
    fetchDashboard();
    return startVisiblePolling(fetchUsage, 30000, { immediate: false });
  }, [fetchDashboard, fetchUsage]);

  useEffect(() => {
    if (conversationId) {
      loadCostSummary();
    }
  }, [conversationId]);

  const loadCostSummary = async () => {
    if (!conversationId) return;
    setLoading(true);
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      const result = await invoke<CostSummary>('get_cost_summary', { conversationId });
      setSummary(result);
    } catch (e) {
      console.error('Failed to load cost summary:', e);
    } finally {
      setLoading(false);
    }
  };

  const saveBudget = async () => {
    try {
      const res = await fetch(`${apiBase}/costs/budget`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          daily_budget: dailyBudget ? parseInt(dailyBudget) : 0,
          monthly_budget: monthlyBudget ? parseInt(monthlyBudget) : 0,
        }),
      });
      if (res.ok) {
        const data = await res.json();
        setUsageStats(data);
        setShowSettings(false);
        fetchDashboard();
      }
    } catch (e) {
      console.error('Failed to save budget:', e);
    }
  };

  const formatCost = (cost: number): string => {
    const digits = cost < 0.001 ? 3 : cost < 0.01 ? 4 : cost < 1 ? 3 : 2;
    const amount = Math.max(cost, 0.001).toLocaleString(locale, {
      style: 'currency', currency: 'USD', minimumFractionDigits: digits, maximumFractionDigits: digits,
    });
    return cost < 0.001 ? t('insights.cost.lessThan', { amount }) : amount;
  };

  const formatTokens = (tokens: number): string => {
    return tokens.toLocaleString(locale, tokens >= 1000
      ? { notation: 'compact', minimumFractionDigits: 1, maximumFractionDigits: 1 } : undefined);
  };

  const formatBudget = (usage: number, limit: number, percent: number | null) => {
    const values = { usage: formatTokens(usage), limit: formatTokens(limit) };
    return percent === null ? t('insights.cost.budgetRatio', values)
      : t('insights.cost.budgetPercent', { ...values, percent });
  };

  const getBudgetBarColor = (percent: number | null) => {
    if (!percent) return 'bg-emerald-500';
    if (percent >= 100) return 'bg-red-500';
    if (percent >= 80) return 'bg-amber-500';
    if (percent >= 50) return 'bg-yellow-500';
    return 'bg-emerald-500';
  };

  const getBudgetTextColor = (percent: number | null) => {
    if (!percent) return 'text-emerald-500';
    if (percent >= 100) return 'text-red-500';
    if (percent >= 80) return 'text-amber-500';
    return 'text-emerald-500';
  };

  const maxTrendTokens = dashboard
    ? Math.max(...dashboard.daily_trend.slice(0, trendDays).map(d => d.total_tokens), 1)
    : 1;

  if (compact) {
    return (
      <div className="bg-deepseek-hover rounded-lg p-4">
        <div className="flex items-center gap-2 mb-2">
          <TrendingUp size={14} className="text-accent-text" />
          <span className="text-xs text-deepseek-textSecondary">{t('insights.cost.today')}</span>
        </div>
        {usageStats ? (
          <div className="flex items-baseline gap-2">
            <span className="text-2xl font-semibold tabular-nums text-deepseek-text">{formatTokens(usageStats.daily_usage)}</span>
            <span className="text-xs text-deepseek-textSecondary">{t('insights.cost.tokens')}</span>
            {usageStats.daily_budget != null && usageStats.daily_budget > 0 && (
              <span className="ml-auto text-xs text-deepseek-textSecondary">{t('insights.cost.dailyLimit', { limit: formatTokens(usageStats.daily_budget) })}</span>
            )}
          </div>
        ) : (
          <span className="text-sm text-deepseek-textSecondary animate-pulse">{t('common.loading')}</span>
        )}
        {budgetWarning && (
          <div className="mt-2 flex items-center gap-1.5 text-xs text-amber-600 dark:text-amber-400">
            <AlertTriangle size={12} />
            <span>{budgetWarning}</span>
          </div>
        )}
      </div>
    );
  }

  return (
    <div className="border-t border-deepseek-border pt-2">
      <button
        onClick={() => setExpanded(!expanded)}
        className="btn btn-secondary w-full justify-between text-[12px]"
      >
        <div className="flex items-center gap-2">
          <Coins size={14} className="text-amber-500" />
          <span className="font-medium">{t('insights.cost.title')}</span>
          {budgetWarning && (
            <AlertTriangle size={12} className="text-amber-500" />
          )}
        </div>
        <div className="flex items-center gap-2">
          {usageStats && (
            <span className="font-mono text-[11px]">
              {usageStats.daily_budget ? formatBudget(usageStats.daily_usage, usageStats.daily_budget, null) : formatTokens(usageStats.daily_usage)}
            </span>
          )}
          {expanded ? <ChevronUp size={14} /> : <ChevronDown size={14} />}
        </div>
      </button>

      {expanded && (
        <div className="px-2 py-2 space-y-3 animate-fade-in">
          {budgetWarning && (
            <div className="flex items-center gap-2 px-2 py-1.5 bg-amber-500/10 border border-amber-500/20 rounded-lg text-[11px] text-amber-600 dark:text-amber-400">
              <AlertTriangle size={12} />
              <span>{budgetWarning}</span>
            </div>
          )}

          {usageStats && (
            <div className="space-y-2">
              {usageStats.daily_budget && (
                <div>
                  <div className="flex items-center justify-between text-[10px] mb-0.5">
                    <span className="text-deepseek-textSecondary">{t('insights.cost.dailyBudget')}</span>
                    <span className={getBudgetTextColor(usageStats.daily_percent)}>
                      {formatBudget(usageStats.daily_usage, usageStats.daily_budget, usageStats.daily_percent)}
                    </span>
                  </div>
                  <div className="h-1.5 bg-deepseek-hover rounded-full overflow-hidden">
                    <div
                      className={`h-full rounded-full transition-all duration-500 ${getBudgetBarColor(usageStats.daily_percent)}`}
                      style={{ width: `${Math.min(usageStats.daily_percent || 0, 100)}%` }}
                    />
                  </div>
                </div>
              )}
              {usageStats.monthly_budget && (
                <div>
                  <div className="flex items-center justify-between text-[10px] mb-0.5">
                    <span className="text-deepseek-textSecondary">{t('insights.cost.monthlyBudget')}</span>
                    <span className={getBudgetTextColor(usageStats.monthly_percent)}>
                      {formatBudget(usageStats.monthly_usage, usageStats.monthly_budget, usageStats.monthly_percent)}
                    </span>
                  </div>
                  <div className="h-1.5 bg-deepseek-hover rounded-full overflow-hidden">
                    <div
                      className={`h-full rounded-full transition-all duration-500 ${getBudgetBarColor(usageStats.monthly_percent)}`}
                      style={{ width: `${Math.min(usageStats.monthly_percent || 0, 100)}%` }}
                    />
                  </div>
                </div>
              )}
            </div>
          )}

          {dashboard && (
            <>
              <div className="grid grid-cols-3 gap-2">
                <div className="bg-deepseek-hover/50 rounded-lg p-2">
                  <div className="text-[10px] text-deepseek-textSecondary mb-0.5">{t('insights.cost.totalCost')}</div>
                  <div className="text-[13px] font-semibold text-amber-600 dark:text-amber-400 font-mono">
                    {formatCost(dashboard.total_cost)}
                  </div>
                </div>
                <div className="bg-deepseek-hover/50 rounded-lg p-2">
                  <div className="text-[10px] text-deepseek-textSecondary mb-0.5">{t('trace.totalTokens')}</div>
                  <div className="text-[13px] font-mono text-deepseek-text">{formatTokens(dashboard.total_tokens)}</div>
                </div>
                <div className="bg-deepseek-hover/50 rounded-lg p-2">
                  <div className="text-[10px] text-deepseek-textSecondary mb-0.5">{t('insights.cost.sessions')}</div>
                  <div className="text-[13px] font-mono text-deepseek-text">{dashboard.session_count}</div>
                </div>
              </div>

              {summary && (
                <div className="grid grid-cols-2 gap-2">
                  <div className="bg-deepseek-hover/50 rounded-lg p-2">
                    <div className="text-[10px] text-deepseek-textSecondary mb-0.5">{t('insights.inputTokens')}</div>
                    <div className="text-[13px] font-mono text-deepseek-text">{formatTokens(summary.total_input_tokens)}</div>
                  </div>
                  <div className="bg-deepseek-hover/50 rounded-lg p-2">
                    <div className="text-[10px] text-deepseek-textSecondary mb-0.5">{t('insights.outputTokens')}</div>
                    <div className="text-[13px] font-mono text-deepseek-text">{formatTokens(summary.total_output_tokens)}</div>
                  </div>
                </div>
              )}

              {dashboard.daily_trend.length > 0 && (
                <div>
                  <div className="flex items-center justify-between mb-1">
                    <div className="text-[10px] text-deepseek-textSecondary flex items-center gap-1">
                      <TrendingUp size={10} />
                      {t('insights.cost.tokenTrend')}
                    </div>
                    <div className="flex gap-1">
                      <button
                        onClick={() => setTrendDays(7)}
                        className={`text-[9px] px-1.5 py-0.5 rounded ${trendDays === 7 ? 'bg-deepseek-hover text-deepseek-text' : 'text-deepseek-textSecondary'}`}
                      >
                        {t('adminPages.dashboard.days', { count: 7 })}
                      </button>
                      <button
                        onClick={() => setTrendDays(30)}
                        className={`text-[9px] px-1.5 py-0.5 rounded ${trendDays === 30 ? 'bg-deepseek-hover text-deepseek-text' : 'text-deepseek-textSecondary'}`}
                      >
                        {t('adminPages.dashboard.days', { count: 30 })}
                      </button>
                    </div>
                  </div>
                  <div className="flex items-end gap-[2px] h-12">
                    {dashboard.daily_trend.slice(0, trendDays).reverse().map((record, i) => (
                      <div
                        key={record.date}
                        className="flex-1 bg-emerald-500/60 rounded-t-sm min-w-[3px] transition-all hover:bg-emerald-400/80 group relative"
                        style={{ height: `${(record.total_tokens / maxTrendTokens) * 100}%` }}
                        title={t('insights.chartValue', { date: record.date, value: formatTokens(record.total_tokens) })}
                      >
                        <div className="absolute bottom-full left-1/2 -translate-x-1/2 mb-1 hidden group-hover:block bg-deepseek-text text-deepseek-bg text-[9px] px-1 py-0.5 rounded whitespace-nowrap z-10">
                          {t('insights.chartValue', { date: record.date.slice(5), value: formatTokens(record.total_tokens) })}
                        </div>
                      </div>
                    ))}
                  </div>
                </div>
              )}

              {Object.keys(dashboard.model_breakdown).length > 0 && (
                <div>
                  <div className="text-[10px] text-deepseek-textSecondary mb-1 flex items-center gap-1">
                    <BarChart3 size={10} />
                    {t('insights.cost.byModel')}
                  </div>
                  <div className="space-y-1">
                    {Object.entries(dashboard.model_breakdown)
                      .sort(([, a], [, b]) => b.total_tokens - a.total_tokens)
                      .map(([model, data]) => (
                        <div key={model} className="flex items-center justify-between text-[11px]">
                          <span className="text-deepseek-textSecondary truncate max-w-[120px]">{model}</span>
                          <div className="flex items-center gap-2">
                            <span className="font-mono text-deepseek-text">{formatTokens(data.total_tokens)}</span>
                            <span className="text-amber-600 dark:text-amber-400 font-mono">{formatCost(data.total_cost)}</span>
                          </div>
                        </div>
                      ))}
                  </div>
                </div>
              )}
            </>
          )}

          <div>
            <button
              onClick={() => setShowSettings(!showSettings)}
              className="flex items-center gap-1 text-[10px] text-deepseek-textSecondary hover:text-deepseek-text transition-colors"
            >
              <Settings size={10} />
              {t('insights.cost.settings')}
            </button>
            {showSettings && (
              <div className="mt-2 space-y-2 bg-deepseek-hover/30 rounded-lg p-2">
                <div>
                  <label className="text-[10px] text-deepseek-textSecondary block mb-0.5">{t('insights.cost.dailyTokenBudget')}</label>
                  <input
                    type="number"
                    value={dailyBudget}
                    onChange={e => setDailyBudget(e.target.value)}
                    aria-label={t('insights.cost.dailyTokenBudget')}
                    placeholder={t('insights.cost.noLimit')}
                    className="field-control w-full text-[11px] font-mono"
                  />
                </div>
                <div>
                  <label className="text-[10px] text-deepseek-textSecondary block mb-0.5">{t('insights.cost.monthlyTokenBudget')}</label>
                  <input
                    type="number"
                    value={monthlyBudget}
                    onChange={e => setMonthlyBudget(e.target.value)}
                    aria-label={t('insights.cost.monthlyTokenBudget')}
                    placeholder={t('insights.cost.noLimit')}
                    className="field-control w-full text-[11px] font-mono"
                  />
                </div>
                <button
                  onClick={saveBudget}
                  className="btn btn-primary gap-1 text-[10px]"
                >
                  <Save size={10} />
                  {t('insights.cost.save')}
                </button>
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
