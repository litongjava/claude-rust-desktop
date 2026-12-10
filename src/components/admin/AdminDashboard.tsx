import { useI18n } from '../../hooks/useI18n';
import React, { useEffect, useState } from 'react';
import { getDashboard, getStatsTrends, getStatsCost } from '../../adminApi';
import { getErrorMessage } from '../../utils/errorHelpers';
import { Users, MessageSquare, Key, Zap, UserPlus, CreditCard, DollarSign, TrendingDown } from 'lucide-react';
import { LineChart, Line, BarChart, Bar, XAxis, YAxis, CartesianGrid, Tooltip, Legend, ResponsiveContainer } from 'recharts';

interface DashboardData {
  totalUsers: number;
  todayNewUsers: number;
  todayMessages: number;
  todayTokensInput: number;
  todayTokensOutput: number;
  keyPool: { total: number; enabled: number; healthy: number; down: number };
  activeSubscriptions: number;
  todayCost: number;
  todayRevenue: number;
  profit?: {
    monthRevenue: number;
    monthRecharge: number;
    totalRevenue: number;
    totalRecharge: number;
  };
}

export default function AdminDashboard() {
  const { t } = useI18n();
  const [data, setData] = useState<DashboardData | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [trends, setTrends] = useState<any[]>([]);
  const [costTrends, setCostTrends] = useState<any[]>([]);
  const [days, setDays] = useState(30);

  const load = () => {
    getDashboard().then(setData).catch(e => setError(getErrorMessage(e, '')));
  };

  const loadCharts = () => {
    getStatsTrends(days).then(setTrends).catch(() => {});
    getStatsCost(days).then(d => setCostTrends(d.dailyCost || [])).catch(() => {});
  };

  useEffect(() => { load(); const timer = setInterval(load, 30000); return () => clearInterval(timer); }, []);
  useEffect(() => { loadCharts(); }, [days]);

  if (error !== null) return <div className="p-8 text-danger" role="alert">{error || t('adminPages.dashboard.loadError')}</div>;
  if (!data) return <div className="p-8 text-deepseek-textSecondary">{t('common.loading')}</div>;

  const formatTokens = (n: number) => {
    if (n >= 1e6) return t('adminPages.dashboard.millions', { count: (n / 1e6).toFixed(1) });
    if (n >= 1e3) return t('adminPages.dashboard.thousands', { count: (n / 1e3).toFixed(1) });
    return String(n);
  };
  const todayCostDollar = (data.todayCost || 0) / 10000; // cost_units to dollars
  const todayRevenueYuan = (data.todayRevenue || 0) / 100;

  const cards = [
    { label: t('adminPages.dashboard.users'), value: data.totalUsers, icon: Users, color: 'bg-blue-500' },
    { label: t('adminPages.dashboard.newToday'), value: data.todayNewUsers, icon: UserPlus, color: 'bg-green-500' },
    { label: t('adminPages.dashboard.messages'), value: data.todayMessages, icon: MessageSquare, color: 'bg-purple-500' },
    { label: t('adminPages.dashboard.inputToday'), value: formatTokens(data.todayTokensInput), icon: Zap, color: 'bg-orange-500' },
    { label: t('adminPages.dashboard.outputToday'), value: formatTokens(data.todayTokensOutput), icon: Zap, color: 'bg-red-500' },
    { label: t('adminPages.dashboard.keys'), value: t('adminPages.dashboard.available', { available: data.keyPool.healthy || 0, total: data.keyPool.total || 0 }), icon: Key, color: 'bg-cyan-500' },
    { label: t('adminPages.dashboard.subscriptions'), value: data.activeSubscriptions, icon: CreditCard, color: 'bg-indigo-500' },
    { label: t('adminPages.dashboard.costToday'), value: t('adminPages.dashboard.usd', { amount: todayCostDollar.toFixed(4) }), icon: TrendingDown, color: 'bg-rose-500' },
    { label: t('adminPages.dashboard.revenueToday'), value: t('adminPages.dashboard.yuan', { amount: todayRevenueYuan.toFixed(2) }), icon: DollarSign, color: 'bg-emerald-500' },
  ];

  // Prepare chart data
  const chartData = trends.map(t => ({
    date: t.date?.slice(5),
    requests: t.requests,
    tokens_output: Math.round((t.tokens_output || 0) / 1000),
    active_users: t.active_users,
    new_users: t.new_users,
    revenue: (t.revenue || 0) / 100,
  }));

  const costChartData = costTrends.map(c => ({
    date: c.date?.slice(5),
    cost: parseFloat((c.total_cost || 0).toFixed(2)),
  }));

  // Merge revenue + cost for comparison
  const comparisonData = chartData.map(d => {
    const costItem = costChartData.find(c => c.date === d.date);
    return { date: d.date, revenue: d.revenue, cost: costItem?.cost || 0 };
  });

  return (
    <div className="p-8">
      <h2 className="text-xl font-semibold text-deepseek-text mb-6">{t('adminPages.dashboard.title')}</h2>
      <div className="grid grid-cols-2 md:grid-cols-3 lg:grid-cols-5 gap-4">
        {cards.map(c => (
          <div key={c.label} className="surface-card p-5 flex items-start gap-4">
            <div className={`${c.color} p-2.5 rounded-lg text-white`}>
              <c.icon size={20} />
            </div>
            <div>
              <div className="text-2xl font-bold text-deepseek-text">{c.value}</div>
              <div className="text-sm text-deepseek-textSecondary mt-0.5">{c.label}</div>
            </div>
          </div>
        ))}
      </div>
      {data.keyPool.down > 0 && (
        <div className="mt-4 p-3 bg-red-50 border border-red-200 rounded-lg text-sm text-red-600">
          {t('adminPages.dashboard.down', { count: data.keyPool.down })}
        </div>
      )}
      {/* Profit Overview */}
      {data.profit && (
        <div className="mt-6 surface-card p-5">
          <h3 className="text-sm font-semibold text-deepseek-text mb-4">{t('adminPages.dashboard.profit')}</h3>
          <div className="grid grid-cols-2 lg:grid-cols-4 gap-4">
            {(() => {
              const p = data.profit!;
              const monthRevenueYuan = p.monthRevenue / 100;
              const monthProfit = monthRevenueYuan - p.monthRecharge;
              const monthRate = monthRevenueYuan > 0 ? ((monthProfit / monthRevenueYuan) * 100).toFixed(1) : '0.0';
              const totalRevenueYuan = p.totalRevenue / 100;
              const totalProfit = totalRevenueYuan - p.totalRecharge;
              const totalRate = totalRevenueYuan > 0 ? ((totalProfit / totalRevenueYuan) * 100).toFixed(1) : '0.0';
              return [
                { label: t('adminPages.dashboard.monthRevenue'), value: t('adminPages.dashboard.yuan', { amount: monthRevenueYuan.toFixed(2) }), color: 'text-emerald-600' },
                { label: t('adminPages.dashboard.monthRecharge'), value: t('adminPages.dashboard.yuan', { amount: p.monthRecharge.toFixed(2) }), color: 'text-orange-600' },
                { label: t('adminPages.dashboard.monthProfit'), value: t('adminPages.dashboard.yuan', { amount: monthProfit.toFixed(2) }), color: monthProfit >= 0 ? 'text-emerald-600' : 'text-red-600' },
                { label: t('adminPages.dashboard.monthMargin'), value: t('adminPages.dashboard.percent', { value: monthRate }), color: Number(monthRate) >= 0 ? 'text-blue-600' : 'text-red-600' },
                { label: t('adminPages.dashboard.totalRevenue'), value: t('adminPages.dashboard.yuan', { amount: totalRevenueYuan.toFixed(2) }), color: 'text-emerald-600' },
                { label: t('adminPages.dashboard.totalRecharge'), value: t('adminPages.dashboard.yuan', { amount: p.totalRecharge.toFixed(2) }), color: 'text-orange-600' },
                { label: t('adminPages.dashboard.totalProfit'), value: t('adminPages.dashboard.yuan', { amount: totalProfit.toFixed(2) }), color: totalProfit >= 0 ? 'text-emerald-600' : 'text-red-600' },
                { label: t('adminPages.dashboard.totalMargin'), value: t('adminPages.dashboard.percent', { value: totalRate }), color: Number(totalRate) >= 0 ? 'text-blue-600' : 'text-red-600' },
              ].map(item => (
                <div key={item.label} className="text-center">
                  <div className={`text-lg font-bold ${item.color}`}>{item.value}</div>
                  <div className="text-xs text-deepseek-textSecondary mt-0.5">{item.label}</div>
                </div>
              ));
            })()}
          </div>
        </div>
      )}
      {/* Trend Charts */}
      <div className="mt-8">
        <div className="flex items-center justify-between mb-4">
          <h3 className="text-lg font-semibold text-deepseek-text">{t('adminPages.dashboard.trends')}</h3>
          <div className="flex gap-1">
            {[7, 30, 90].map(d => (
              <button key={d} onClick={() => setDays(d)}
                aria-pressed={days === d} className={`btn btn-sm ${days === d ? 'btn-primary' : 'btn-secondary'}`}>
                {t('adminPages.dashboard.days', { count: d })}
              </button>
            ))}
          </div>
        </div>
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
          <div className="surface-card p-5">
            <h4 className="text-sm font-medium text-deepseek-textSecondary mb-3">{t('adminPages.dashboard.dailyRequests')}</h4>
            <ResponsiveContainer width="100%" height={240}>
              <LineChart data={chartData}>
                <CartesianGrid strokeDasharray="3 3" />
                <XAxis dataKey="date" tick={{ fontSize: 11 }} />
                <YAxis yAxisId="left" tick={{ fontSize: 11 }} />
                <YAxis yAxisId="right" orientation="right" tick={{ fontSize: 11 }} />
                <Tooltip />
                <Legend />
                <Line yAxisId="left" type="monotone" dataKey="requests" stroke="var(--info)" name={t('adminPages.dashboard.requests')} dot={false} />
                <Line yAxisId="right" type="monotone" dataKey="tokens_output" stroke="var(--warning)" name={t('adminPages.dashboard.outputTokens')} dot={false} />
              </LineChart>
            </ResponsiveContainer>
          </div>
          <div className="surface-card p-5">
            <h4 className="text-sm font-medium text-deepseek-textSecondary mb-3">{t('adminPages.dashboard.userTrends')}</h4>
            <ResponsiveContainer width="100%" height={240}>
              <LineChart data={chartData}>
                <CartesianGrid strokeDasharray="3 3" />
                <XAxis dataKey="date" tick={{ fontSize: 11 }} />
                <YAxis tick={{ fontSize: 11 }} />
                <Tooltip />
                <Legend />
                <Line type="monotone" dataKey="active_users" stroke="var(--info)" name={t('adminPages.dashboard.activeUsers')} dot={false} />
                <Line type="monotone" dataKey="new_users" stroke="var(--success)" name={t('adminPages.dashboard.registrations')} dot={false} />
              </LineChart>
            </ResponsiveContainer>
          </div>
          <div className="surface-card p-5">
            <h4 className="text-sm font-medium text-deepseek-textSecondary mb-3">{t('adminPages.dashboard.dailyRevenue')}</h4>
            <ResponsiveContainer width="100%" height={240}>
              <BarChart data={chartData}>
                <CartesianGrid strokeDasharray="3 3" />
                <XAxis dataKey="date" tick={{ fontSize: 11 }} />
                <YAxis tick={{ fontSize: 11 }} />
                <Tooltip />
                <Bar dataKey="revenue" fill="var(--success)" name={t('adminPages.dashboard.revenueCny')} radius={[4, 4, 0, 0]} />
              </BarChart>
            </ResponsiveContainer>
          </div>
          <div className="surface-card p-5">
            <h4 className="text-sm font-medium text-deepseek-textSecondary mb-3">{t('adminPages.dashboard.comparison')}</h4>
            <ResponsiveContainer width="100%" height={240}>
              <LineChart data={comparisonData}>
                <CartesianGrid strokeDasharray="3 3" />
                <XAxis dataKey="date" tick={{ fontSize: 11 }} />
                <YAxis tick={{ fontSize: 11 }} />
                <Tooltip />
                <Legend />
                <Line type="monotone" dataKey="cost" stroke="var(--danger)" name={t('adminPages.dashboard.cost')} dot={false} />
                <Line type="monotone" dataKey="revenue" stroke="var(--success)" name={t('adminPages.dashboard.revenue')} dot={false} />
              </LineChart>
            </ResponsiveContainer>
          </div>
        </div>
      </div>
    </div>
  );
}