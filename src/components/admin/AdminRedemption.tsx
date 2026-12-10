import { getErrorMessage } from '../../utils/errorHelpers';
import { useI18n } from '../../hooks/useI18n';
import React, { useEffect, useState, useCallback } from 'react';
import { getPlans, generateRedemptionCodes, getRedemptionCodes, disableRedemptionCodes } from '../../adminApi';
import { Plus, Ban, Copy, ChevronLeft, ChevronRight, RefreshCw, X, Check } from 'lucide-react';
import { copyToClipboard } from '../../utils/clipboard';

interface Code {
  id: number;
  code: string;
  plan_id: number;
  plan_name: string;
  status: string;
  batch_id: string;
  note: string | null;
  created_at: string;
  used_at: string | null;
  used_by: string | null;
  expires_at: string | null;
}

interface Stats { total: number; unused: number; used: number; expired: number; disabled: number; }

const STATUS_COLORS: Record<string, string> = {
  unused: 'bg-green-100 text-green-600',
  used: 'bg-blue-100 text-blue-600',
  expired: 'bg-deepseek-bg text-deepseek-textSecondary',
  disabled: 'bg-red-100 text-red-600',
};

const STATUS_KEYS: Record<string, string> = {
  unused: 'adminPages.redemption.unused', used: 'adminPages.redemption.used', expired: 'h5.expired', disabled: 'tasks.disabled',
};

export default function AdminRedemption() {
  const { t } = useI18n();
  const [codes, setCodes] = useState<Code[]>([]);
  const [stats, setStats] = useState<Stats>({ total: 0, unused: 0, used: 0, expired: 0, disabled: 0 });
  const [total, setTotal] = useState(0);
  const [page, setPage] = useState(1);
  const [statusFilter, setStatusFilter] = useState('');
  const [batchFilter, setBatchFilter] = useState('');
  const [error, setError] = useState<string | { key: string }>('');
  const [plans, setPlans] = useState<any[]>([]);
  const [showGenerate, setShowGenerate] = useState(false);
  const [genForm, setGenForm] = useState({ plan_id: 0, count: 10, expires_days: 90, note: '' });
  const [generatedCodes, setGeneratedCodes] = useState<string[]>([]);
  const [loading, setLoading] = useState(false);
  const [copyFeedback, setCopyFeedback] = useState(false);
  const [quickLoadingPlanId, setQuickLoadingPlanId] = useState<number | null>(null);
  const [quickCopiedPlanId, setQuickCopiedPlanId] = useState<number | null>(null);
  const limit = 20;

  const load = useCallback(async () => {
    try {
      const params: any = { page, limit };
      if (statusFilter) params.status = statusFilter;
      if (batchFilter) params.batch_id = batchFilter;
      const data = await getRedemptionCodes(params);
      setCodes(data.codes);
      setStats(data.stats);
      setTotal(data.pagination.total);
    } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.redemption.loadError' }); }
  }, [page, statusFilter, batchFilter]);

  useEffect(() => { load(); }, [load]);
  useEffect(() => {
    getPlans().then((p: any[]) => {
      const active = p.filter((x: any) => x.is_active);
      setPlans(active);
      if (active.length > 0 && !genForm.plan_id) setGenForm(f => ({ ...f, plan_id: active[0].id }));
    }).catch(() => { });
  }, []);

  const handleGenerate = async () => {
    if (!genForm.plan_id) { setError({ key: 'adminPages.redemption.choosePlan' }); return; }
    setLoading(true);
    try {
      const res = await generateRedemptionCodes(genForm);
      setGeneratedCodes(res.codes);
      await load();
    } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.redemption.generateError' }); }
    setLoading(false);
  };

  const handleDisable = async (code: string) => {
    if (!confirm(t('adminPages.redemption.confirmDisable', { code }))) return;
    try { await disableRedemptionCodes([code]); await load(); } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.redemption.disableError' }); }
  };

  const copyAll = async () => {
    const success = await copyToClipboard(generatedCodes.join('\n'));
    if (success) {
      setCopyFeedback(true);
      setTimeout(() => setCopyFeedback(false), 2000);
    } else {
      setError({ key: 'adminPages.redemption.copyError' });
    }
  };

  const buildRedeemMessage = (code: string) =>
    t('adminPages.redemption.message', { code, product: 'DeepSeek Code' });

  const handleQuickGenerateAndCopy = async (plan: any) => {
    if (!plan?.id) return;
    setError('');
    setQuickLoadingPlanId(plan.id);
    try {
      const res = await generateRedemptionCodes({
        plan_id: plan.id,
        count: 1,
        expires_days: genForm.expires_days,
        note: genForm.note || t('adminPages.redemption.quickNote'),
      });
      const code = Array.isArray(res?.codes) ? res.codes[0] : '';
      if (!code) throw new Error(t('adminPages.redemption.generateError'));
      setGeneratedCodes([code]);
      await load();
      const copied = await copyToClipboard(buildRedeemMessage(code));
      if (!copied) {
        throw new Error(t('adminPages.redemption.copyCodeError', { code }));
      }
      setQuickCopiedPlanId(plan.id);
      setTimeout(() => setQuickCopiedPlanId((prev) => (prev === plan.id ? null : prev)), 2000);
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'adminPages.redemption.generateError' });
    } finally {
      setQuickLoadingPlanId(null);
    }
  };

  const totalPages = Math.ceil(total / limit);

  return (
    <div className="p-8">
      <div className="flex items-center justify-between mb-6">
        <h2 className="text-xl font-semibold text-deepseek-text">{t('adminPages.redemption.title')}</h2>
        <div className="flex gap-2">
          <button onClick={load} className="btn btn-secondary gap-1.5">
            <RefreshCw size={14} /> {t('customize.refresh')}
          </button>
          <button onClick={() => { setShowGenerate(true); setGeneratedCodes([]); }}
            className="btn btn-primary gap-1.5">
            <Plus size={14} /> {t('adminPages.redemption.generate')}
          </button>
        </div>
      </div>

      {error && (
        <div className="mb-4 p-3 bg-red-50 border border-red-200 rounded-lg text-sm text-red-600">
          {typeof error === 'string' ? error : t(error.key)}
          <button onClick={() => setError('')} className="btn btn-secondary ml-2">{t('common.close')}</button>
        </div>
      )}

      {plans.length > 0 && (
        <div className="mb-4 p-4 surface-card border border-deepseek-border rounded-xl">
          <div className="text-sm font-medium text-deepseek-text mb-2">{t('adminPages.redemption.quick')}</div>
          <div className="grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-4 gap-2">
            {plans.slice(0, 4).map((plan: any) => {
              const isLoading = quickLoadingPlanId === plan.id;
              const copied = quickCopiedPlanId === plan.id;
              return (
                <button
                  key={`quick-${plan.id}`}
                  onClick={() => handleQuickGenerateAndCopy(plan)}
                  disabled={isLoading}
                  className="btn btn-secondary disabled:opacity-60 disabled:cursor-not-allowed"
                >
                  {isLoading ? t('designPage.generating') : copied ? t('chat.copied') : t('adminPages.redemption.quickPlan', { name: plan.name })}
                </button>
              );
            })}
          </div>
          <div className="mt-2 text-xs text-deepseek-textSecondary">{t('adminPages.redemption.quickHint')}</div>
        </div>
      )}

      <div className="flex gap-3 mb-4">
        {Object.keys(STATUS_KEYS).map(s => (
          <span key={s} className={`text-xs px-2.5 py-1 rounded-full ${STATUS_COLORS[s]}`}>
            {t('adminPages.redemption.statusCount', { status: t(STATUS_KEYS[s]), count: stats[s as keyof Stats] || 0 })}
          </span>
        ))}
      </div>
      <div className="flex gap-2 mb-4">
        <select value={statusFilter} onChange={e => { setStatusFilter(e.target.value); setPage(1); }}
          className="field-control text-sm">
          <option value="">{t('adminPages.redemption.allStatuses')}</option>
          {Object.entries(STATUS_KEYS).map(([status, key]) => <option key={status} value={status}>{t(key)}</option>)}
        </select>
        <input placeholder={t('adminPages.redemption.batchId')} value={batchFilter} onChange={e => setBatchFilter(e.target.value)}
          onKeyDown={e => e.key === 'Enter' && load()}
          className="field-control w-64 text-sm" />
      </div>

      <div className="surface-card border border-deepseek-border rounded-xl overflow-hidden">
        <table className="w-full text-sm">
          <thead className="bg-deepseek-bg border-b border-deepseek-border">
            <tr>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.redemption.code')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.plans.plan')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('trace.status')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.redemption.batch')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('settings.createdAt')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.redemption.usedOrExpires')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.redemption.usedBy')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.announcements.actions')}</th>
            </tr>
          </thead>
          <tbody>
            {codes.length === 0 && (
              <tr><td colSpan={8} className="px-4 py-8 text-center text-deepseek-textSecondary">{t('adminPages.redemption.empty')}</td></tr>
            )}
            {codes.map(c => (
              <tr key={c.id} className="border-b border-deepseek-border">
                <td className="px-4 py-3 font-mono text-xs text-gray-700">{c.code}</td>
                <td className="px-4 py-3 text-gray-600">{c.plan_name || t('adminPages.notSet')}</td>
                <td className="px-4 py-3">
                  <span className={`text-xs px-2 py-0.5 rounded-full ${STATUS_COLORS[c.status] || 'bg-deepseek-bg text-deepseek-textSecondary'}`}>
                    {Object.prototype.hasOwnProperty.call(STATUS_KEYS, c.status) ? t(STATUS_KEYS[c.status]) : c.status}
                  </span>
                </td>
                <td className="px-4 py-3 text-xs text-gray-400 max-w-[120px] truncate" title={c.batch_id}>{c.batch_id}</td>
                <td className="px-4 py-3 text-xs text-gray-400">{c.created_at?.slice(0, 16)}</td>
                <td className="px-4 py-3 text-xs text-gray-400">
                  {c.used_at ? t('adminPages.redemption.usedAt', { date: c.used_at.slice(0, 16) }) : c.expires_at ? t('adminPages.users.expires', { date: c.expires_at.slice(0, 16) }) : t('adminPages.notSet')}
                </td>
                <td className="px-4 py-3 text-xs text-gray-400">{c.used_by || t('adminPages.notSet')}</td>
                <td className="px-4 py-3">
                  {c.status === 'unused' && (
                    <button onClick={() => handleDisable(c.code)} className="btn btn-secondary p-1.5 hover:text-red-500" title={t('tasks.disable')}>
                      <Ban size={14} />
                    </button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {totalPages > 1 && (
        <div className="flex items-center justify-between mt-4">
          <span className="text-sm text-deepseek-textSecondary">{t('adminPages.redemption.total', { count: total })}</span>
          <div className="flex items-center gap-2">
            <button onClick={() => setPage(p => Math.max(1, p - 1))} disabled={page <= 1} aria-label={t('common.previous')}
              className="btn btn-secondary p-1.5 disabled:opacity-30">
              <ChevronLeft size={16} />
            </button>
            <span className="text-sm text-deepseek-textSecondary">{t('adminPages.pagination.page', { page, total: totalPages })}</span>
            <button onClick={() => setPage(p => Math.min(totalPages, p + 1))} disabled={page >= totalPages} aria-label={t('common.next')}
              className="btn btn-secondary p-1.5 disabled:opacity-30">
              <ChevronRight size={16} />
            </button>
          </div>
        </div>
      )}

      {showGenerate && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40">
          <div className="surface-card rounded-2xl shadow-xl w-[480px] p-6">
            <div className="flex items-center justify-between mb-4">
              <h3 className="text-base font-semibold text-deepseek-text">{t('adminPages.redemption.generate')}</h3>
              <button aria-label={t('common.close')} onClick={() => setShowGenerate(false)} className="btn btn-secondary"><X size={18} /></button>
            </div>
            {generatedCodes.length > 0 ? (
              <div>
                <div className="flex items-center justify-between mb-2">
                  <span className="text-sm text-green-600">{t('adminPages.redemption.generated', { count: generatedCodes.length })}</span>
                  <button onClick={copyAll} className="btn btn-secondary gap-1 hover:text-blue-600">
                    {copyFeedback ? <Check size={12} /> : <Copy size={12} />} {copyFeedback ? t('chat.copied') : t('adminPages.redemption.copyAll')}
                  </button>
                </div>
                <div className="bg-deepseek-bg rounded-lg p-3 max-h-60 overflow-auto font-mono text-xs space-y-1">
                  {generatedCodes.map(c => <div key={c}>{c}</div>)}
                </div>
              </div>
            ) : (
              <div className="space-y-3">
                <div>
                  <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.redemption.planRequired')}</label>
                  <select value={genForm.plan_id} onChange={e => setGenForm({ ...genForm, plan_id: Number(e.target.value) })}
                    className="field-control w-full text-sm">
                    {plans.map(p => <option key={p.id} value={p.id}>{t('adminPages.redemption.planPrice', { name: p.name, price: t('adminPages.dashboard.yuan', { amount: (p.price / 100).toFixed(2) }) })}</option>)}
                  </select>
                </div>
                <div className="grid grid-cols-2 gap-3">
                  <div>
                    <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.redemption.quantity')}</label>
                    <input type="number" min={1} max={100} value={genForm.count}
                      onChange={e => setGenForm({ ...genForm, count: Number(e.target.value) })}
                      className="field-control w-full text-sm" />
                  </div>
                  <div>
                    <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.redemption.validDays')}</label>
                    <input type="number" value={genForm.expires_days}
                      onChange={e => setGenForm({ ...genForm, expires_days: Number(e.target.value) })}
                      className="field-control w-full text-sm" />
                  </div>
                </div>
                <input placeholder={t('adminPages.keyPool.optionalNote')} value={genForm.note} onChange={e => setGenForm({ ...genForm, note: e.target.value })}
                  className="field-control w-full text-sm" />
                <button onClick={handleGenerate} disabled={loading}
                  className="btn btn-primary w-full disabled:opacity-50">
                  {loading ? t('designPage.generating') : t('adminPages.redemption.generate')}
                </button>
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
