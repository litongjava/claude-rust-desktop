import { getErrorMessage } from '../../utils/errorHelpers';
import { useI18n } from '../../hooks/useI18n';
import React, { useEffect, useState, useCallback } from 'react';
import { getPlans, addPlan, updatePlan, deletePlan, togglePlan } from '../../adminApi';
import { Plus, Trash2, Power, Edit2, X, Check, RefreshCw } from 'lucide-react';

interface Plan {
  id: number;
  name: string;
  price: number;
  duration_days: number;
  token_quota: number;
  storage_quota: number;
  description: string | null;
  is_active: number;
  created_at: string;
  window_budget: number;
  weekly_budget: number;
}

const EMPTY_FORM = {
  name: '', price_yuan: '', duration_days: 30, quota_dollar: '',
  storage_quota_mb: '', description: '', window_budget: '', weekly_budget: '',
};

export default function AdminPlans() {
  const { t } = useI18n();
  const [plans, setPlans] = useState<Plan[]>([]);
  const [showForm, setShowForm] = useState(false);
  const [editId, setEditId] = useState<number | null>(null);
  const [form, setForm] = useState(EMPTY_FORM);
  const [error, setError] = useState<string | { key: string }>('');
  const [loading, setLoading] = useState(false);

  const load = useCallback(async () => {
    try { setPlans(await getPlans()); } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.plans.loadError' }); }
  }, []);

  useEffect(() => { load(); }, [load]);

  const handleSave = async () => {
    if (!form.name || !form.price_yuan || !form.quota_dollar) {
      setError({ key: 'adminPages.plans.required' }); return;
    }
    setLoading(true);
    const data = {
      name: form.name,
      price: Math.round(parseFloat(form.price_yuan) * 100),
      duration_days: form.duration_days,
      token_quota: Math.round(parseFloat(form.quota_dollar) * 10000),
      storage_quota: form.storage_quota_mb ? Math.round(parseFloat(form.storage_quota_mb) * 1024 * 1024) : 104857600,
      description: form.description || null,
      window_budget: form.window_budget ? parseFloat(form.window_budget) : 0,
      weekly_budget: form.weekly_budget ? parseFloat(form.weekly_budget) : 0,
    };
    try {
      if (editId !== null) await updatePlan(editId, data);
      else await addPlan(data);
      setShowForm(false); setEditId(null); setForm(EMPTY_FORM);
      await load();
    } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.plans.saveError' }); }
    setLoading(false);
  };

  const handleDelete = async (id: number) => {
    if (!confirm(t('adminPages.plans.confirmDelete'))) return;
    try { await deletePlan(id); await load(); } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.plans.deleteError' }); }
  };

  const handleToggle = async (id: number) => {
    try { await togglePlan(id); await load(); } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.plans.toggleError' }); }
  };

  const startEdit = (p: Plan) => {
    setEditId(p.id); setShowForm(true);
    setForm({
      name: p.name,
      price_yuan: (p.price / 100).toString(),
      duration_days: p.duration_days,
      quota_dollar: (p.token_quota / 10000).toString(),
      storage_quota_mb: (p.storage_quota / 1024 / 1024).toFixed(0),
      description: p.description || '',
      window_budget: (p.window_budget || 0).toString(),
      weekly_budget: (p.weekly_budget || 0).toString(),
    });
  };

  return (
    <div className="p-8">
      <div className="flex items-center justify-between mb-6">
        <h2 className="text-xl font-semibold text-deepseek-text">{t('admin.plans')}</h2>
        <div className="flex gap-2">
          <button onClick={load} className="btn btn-secondary gap-1.5">
            <RefreshCw size={14} /> {t('customize.refresh')}
          </button>
          <button onClick={() => { setShowForm(true); setEditId(null); setForm(EMPTY_FORM); }}
            className="btn btn-primary gap-1.5">
            <Plus size={14} /> {t('adminPages.plans.add')}
          </button>
        </div>
      </div>

      {error && (
        <div className="mb-4 p-3 bg-red-50 border border-red-200 rounded-lg text-sm text-red-600">
          {typeof error === 'string' ? error : t(error.key)}
          <button onClick={() => setError('')} className="btn btn-secondary ml-2">{t('common.close')}</button>
        </div>
      )}

      {showForm && (
        <div className="mb-6 surface-card border border-deepseek-border rounded-xl p-5">
          <h3 className="text-sm font-medium text-deepseek-text mb-3">{editId !== null ? t('adminPages.plans.edit') : t('adminPages.plans.add')}</h3>
          <div className="grid grid-cols-2 gap-3">
            <input placeholder={t('adminPages.plans.nameRequired')} value={form.name} onChange={e => setForm({...form, name: e.target.value})}
              className="field-control text-sm" />
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.plans.priceRequired')}</label>
              <input type="number" step="0.01" placeholder={t('adminPages.plans.example', { value: '49.00' })} value={form.price_yuan} onChange={e => setForm({...form, price_yuan: e.target.value})}
                className="field-control w-full text-sm" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.plans.durationDays')}</label>
              <input type="number" value={form.duration_days} onChange={e => setForm({...form, duration_days: Number(e.target.value)})}
                className="field-control w-full text-sm" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.plans.quotaRequired')}</label>
              <input type="number" step="0.01" placeholder={t('adminPages.plans.example', { value: '10' })} value={form.quota_dollar} onChange={e => setForm({...form, quota_dollar: e.target.value})}
                className="field-control w-full text-sm" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.plans.storageQuota')}</label>
              <input type="number" placeholder={t('adminPages.plans.example', { value: '100' })} value={form.storage_quota_mb} onChange={e => setForm({...form, storage_quota_mb: e.target.value})}
                className="field-control w-full text-sm" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.plans.windowBudgetUsd')}</label>
              <input type="number" step="0.1" placeholder={t('adminPages.plans.example', { value: '6.0' })} value={form.window_budget} onChange={e => setForm({...form, window_budget: e.target.value})}
                className="field-control w-full text-sm" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.plans.weeklyBudgetUsd')}</label>
              <input type="number" step="0.1" placeholder={t('adminPages.plans.example', { value: '17.3' })} value={form.weekly_budget} onChange={e => setForm({...form, weekly_budget: e.target.value})}
                className="field-control w-full text-sm" />
            </div>
            <input placeholder={t('tasks.description')} value={form.description} onChange={e => setForm({...form, description: e.target.value})}
              className="field-control text-sm" />
          </div>
          <div className="flex gap-2 mt-3">
            <button onClick={handleSave} disabled={loading}
              className="btn btn-primary gap-1.5 disabled:opacity-50">
              <Check size={14} /> {loading ? t('sidebar.saving') : t('adminPages.plans.save')}
            </button>
            <button onClick={() => { setShowForm(false); setEditId(null); }}
              className="btn btn-secondary gap-1.5">
              <X size={14} /> {t('common.cancel')}
            </button>
          </div>
        </div>
      )}
      <div className="surface-card border border-deepseek-border rounded-xl overflow-hidden">
        <table className="w-full text-sm">
          <thead className="bg-deepseek-bg border-b border-deepseek-border">
            <tr>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('customize.name')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.plans.price')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('trace.duration')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.plans.quota')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.plans.windowBudget')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.plans.weeklyBudget')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('settings.storageLabel')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('trace.status')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.announcements.actions')}</th>
            </tr>
          </thead>
          <tbody>
            {plans.length === 0 && (
              <tr><td colSpan={9} className="px-4 py-8 text-center text-deepseek-textSecondary">{t('adminPages.plans.empty')}</td></tr>
            )}
            {plans.map(p => (
              <tr key={p.id} className={`border-b border-deepseek-border ${!p.is_active ? 'opacity-50' : ''}`}>
                <td className="px-4 py-3">
                  <div className="font-medium text-gray-800">{p.name}</div>
                  {p.description && <div className="text-xs text-gray-400 mt-0.5">{p.description}</div>}
                </td>
                <td className="px-4 py-3 text-deepseek-textSecondary">{t('adminPages.dashboard.yuan', { amount: (p.price / 100).toFixed(2) })}</td>
                <td className="px-4 py-3 text-deepseek-textSecondary">{t('adminPages.dashboard.days', { count: p.duration_days })}</td>
                <td className="px-4 py-3 text-deepseek-textSecondary">{t('adminPages.dashboard.usd', { amount: (p.token_quota / 10000).toFixed(2) })}</td>
                <td className="px-4 py-3 text-deepseek-textSecondary">{t('adminPages.dashboard.usd', { amount: (p.window_budget || 0).toFixed(1) })}</td>
                <td className="px-4 py-3 text-deepseek-textSecondary">{p.weekly_budget ? t('adminPages.dashboard.usd', { amount: p.weekly_budget.toFixed(1) }) : t('adminPages.notSet')}</td>
                <td className="px-4 py-3 text-deepseek-textSecondary">{t('adminPages.plans.megabytes', { value: (p.storage_quota / 1024 / 1024).toFixed(0) })}</td>
                <td className="px-4 py-3">
                  <span className={`text-xs px-2 py-0.5 rounded-full ${p.is_active ? 'bg-green-100 text-green-600' : 'bg-deepseek-bg text-deepseek-textSecondary'}`}>
                    {p.is_active ? t('settings.activeLabel') : t('adminPages.plans.inactive')}
                  </span>
                </td>
                <td className="px-4 py-3">
                  <div className="flex items-center gap-1">
                    <button onClick={() => startEdit(p)} className="btn btn-secondary p-1.5 hover:text-blue-500" title={t('sidebar.edit')}><Edit2 size={14} /></button>
                    <button onClick={() => handleToggle(p.id)} className="btn btn-secondary p-1.5 hover:text-yellow-500" title={p.is_active ? t('adminPages.plans.deactivate') : t('adminPages.plans.activate')}><Power size={14} /></button>
                    <button onClick={() => handleDelete(p.id)} className="btn btn-secondary p-1.5 hover:text-red-500" title={t('common.delete')}><Trash2 size={14} /></button>
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}