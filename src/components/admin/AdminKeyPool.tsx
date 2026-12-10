import { useI18n } from '../../hooks/useI18n';
import { getErrorMessage } from '../../utils/errorHelpers';
import React, { useEffect, useState, useCallback } from 'react';
import { getKeys, addKey, updateKey, deleteKey, toggleKey, getPoolStatus, getRecharges, addRecharge, deleteRecharge, getUpstreamRoutes, updateUpstreamRoutes } from '../../adminApi';
import { Plus, Trash2, Power, RefreshCw, Edit2, X, Check, DollarSign, ChevronDown, ChevronUp } from 'lucide-react';

interface ApiKey {
  id: number;
  api_key: string;
  base_url: string;
  relay_name: string | null;
  relay_url: string | null;
  max_concurrency: number;
  enabled: number;
  priority: number;
  weight: number;
  note: string | null;
  health_status: string;
  consecutive_errors: number;
  daily_tokens_input: number;
  daily_tokens_output: number;
  daily_request_count: number;
  last_request_at: string | null;
  last_error: string | null;
  created_at: string;
  input_rate: number;
  output_rate: number;
  group_multiplier: number;
  charge_rate: number;
}

interface PoolItem {
  id: number;
  current_concurrency: number;
  health_status: string;
}

type ModelGroup = 'opus' | 'sonnet' | 'haiku' | 'gpt';

interface UpstreamRouteItem {
  model_group: ModelGroup;
  base_url: string;
  preferred_key_id: number | null;
  updated_at?: string | null;
}

type UpstreamRouteMap = Record<ModelGroup, UpstreamRouteItem>;

const EMPTY_FORM = {
  api_key: '', base_url: '', relay_name: '', relay_url: '',
  max_concurrency: 3, priority: 0, weight: 1, note: '',
  input_rate: 0, output_rate: 0, group_multiplier: 1.0, charge_rate: 0,
};

const EMPTY_ROUTE_MAP: UpstreamRouteMap = {
  opus: { model_group: 'opus', base_url: '', preferred_key_id: null },
  sonnet: { model_group: 'sonnet', base_url: '', preferred_key_id: null },
  haiku: { model_group: 'haiku', base_url: '', preferred_key_id: null },
  gpt: { model_group: 'gpt', base_url: '', preferred_key_id: null },
};

function StatusDot({ status }: { status: string }) {
  const { t } = useI18n();
  const label = status === 'healthy' ? t('adminPages.keyPool.healthy')
    : status === 'degraded' ? t('adminPages.keyPool.degraded')
    : status === 'down' ? t('adminPages.keyPool.down') : status;
  const color = status === 'healthy' ? 'bg-green-500' : status === 'degraded' ? 'bg-yellow-500' : 'bg-red-500';
  return <span className={`inline-block w-2.5 h-2.5 rounded-full ${color}`} title={label} />;
}

export default function AdminKeyPool() {
  const { t } = useI18n();
  const [keys, setKeys] = useState<ApiKey[]>([]);
  const [pool, setPool] = useState<PoolItem[]>([]);
  const [showAdd, setShowAdd] = useState(false);
  const [editId, setEditId] = useState<number | null>(null);
  const [form, setForm] = useState(EMPTY_FORM);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [showRecharge, setShowRecharge] = useState(false);
  const [rechargeForm, setRechargeForm] = useState({ amount_cny: '', key_ids: [] as number[], remark: '' });
  const [recharges, setRecharges] = useState<any[]>([]);
  const [showRechargeList, setShowRechargeList] = useState(false);
  const [upstreamRoutes, setUpstreamRoutes] = useState<UpstreamRouteMap>(EMPTY_ROUTE_MAP);
  const [savingRoutes, setSavingRoutes] = useState(false);

  const load = useCallback(async () => {
    try {
      const [k, p, routeResp] = await Promise.all([getKeys(), getPoolStatus(), getUpstreamRoutes()]);
      setKeys(k);
      setPool(p);
      if (routeResp && routeResp.routes) {
        setUpstreamRoutes({
          opus: routeResp.routes.opus || EMPTY_ROUTE_MAP.opus,
          sonnet: routeResp.routes.sonnet || EMPTY_ROUTE_MAP.sonnet,
          haiku: routeResp.routes.haiku || EMPTY_ROUTE_MAP.haiku,
          gpt: routeResp.routes.gpt || EMPTY_ROUTE_MAP.gpt,
        });
      }
    } catch (e: unknown) { setError(getErrorMessage(e, '')); }
  }, []);

  useEffect(() => { load(); const timer = setInterval(load, 10000); return () => clearInterval(timer); }, [load]);

  const handleAdd = async () => {
    if (!form.api_key || !form.base_url) { setError(t('adminPages.keyPool.required')); return; }
    setLoading(true);
    try {
      await addKey(form);
      setForm(EMPTY_FORM);
      setShowAdd(false);
      await load();
    } catch (e: unknown) { setError(getErrorMessage(e, '') || t('adminPages.keyPool.addError')); }
    setLoading(false);
  };

  const handleUpdate = async () => {
    if (editId === null) return;
    setLoading(true);
    try {
      await updateKey(editId, form);
      setEditId(null);
      setForm(EMPTY_FORM);
      await load();
    } catch (e: unknown) { setError(getErrorMessage(e, '') || t('adminPages.keyPool.updateError')); }
    setLoading(false);
  };

  const handleDelete = async (id: number) => {
    if (!confirm(t('adminPages.keyPool.confirmDelete'))) return;
    try { await deleteKey(id); await load(); } catch (e: unknown) { setError(getErrorMessage(e, '') || t('adminPages.keyPool.deleteError')); }
  };

  const handleToggle = async (id: number) => {
    try { await toggleKey(id); await load(); } catch (e: unknown) { setError(getErrorMessage(e, '') || t('adminPages.keyPool.toggleError')); }
  };

  const startEdit = (k: ApiKey) => {
    setEditId(k.id);
    setShowAdd(false);
    setForm({
      api_key: '', base_url: k.base_url, relay_name: k.relay_name || '',
      relay_url: k.relay_url || '', max_concurrency: k.max_concurrency,
      priority: k.priority, weight: k.weight, note: k.note || '',
      input_rate: k.input_rate || 0, output_rate: k.output_rate || 0,
      group_multiplier: k.group_multiplier || 1.0, charge_rate: k.charge_rate || 0,
    });
  };

  const getConcurrency = (id: number) => {
    const p = pool.find(p => p.id === id);
    return p ? p.current_concurrency : 0;
  };

  const updateRoute = (group: ModelGroup, patch: Partial<UpstreamRouteItem>) => {
    setUpstreamRoutes(prev => ({
      ...prev,
      [group]: { ...prev[group], ...patch, model_group: group },
    }));
  };

  const handleRouteKeyChange = (group: ModelGroup, value: string) => {
    const keyId = value ? Number(value) : null;
    const key = keyId ? keys.find(k => k.id === keyId) : null;
    updateRoute(group, {
      preferred_key_id: keyId,
      base_url: key ? key.base_url : upstreamRoutes[group].base_url,
    });
  };

  const handleSaveRoutes = async () => {
    setSavingRoutes(true);
    try {
      await updateUpstreamRoutes(upstreamRoutes);
      await load();
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || t('adminPages.keyPool.routeError'));
    }
    setSavingRoutes(false);
  };

  return (
    <div className="p-8">
      <div className="flex items-center justify-between mb-6">
        <h2 className="text-xl font-semibold text-deepseek-text">{t('adminPages.keyPool.title')}</h2>
        <div className="flex gap-2">
          <button onClick={load} className="btn btn-secondary">
            <RefreshCw size={14} /> {t('customize.refresh')}
          </button>
          <button onClick={() => { setShowRecharge(true); setRechargeForm({ amount_cny: '', key_ids: [], remark: '' }); }}
            className="btn btn-primary">
            <DollarSign size={14} /> {t('adminPages.keyPool.addRecharge')}
          </button>
          <button onClick={() => { setShowAdd(true); setEditId(null); setForm(EMPTY_FORM); }}
            className="btn btn-primary">
            <Plus size={14} /> {t('adminPages.keyPool.add')}
          </button>
        </div>
      </div>

      {error !== null && (
        <div role="alert" className="mb-4 alert-danger">
          {error || t('adminPages.keyPool.loadError')}
          <button onClick={() => setError(null)} className="btn btn-secondary btn-sm ml-2">{t('common.close')}</button>
        </div>
      )}

      <div className="mb-6 surface-card p-5">
        <div className="flex items-center justify-between mb-3">
          <h3 className="text-sm font-medium text-deepseek-text">{t('adminPages.keyPool.routes')}</h3>
          <button
            onClick={handleSaveRoutes}
            disabled={savingRoutes}
            className="btn btn-primary"
          >
            {savingRoutes ? t('projectDialogs.saving') : t('adminPages.keyPool.saveRoutes')}
          </button>
        </div>
        <div className="text-xs text-deepseek-textSecondary mb-3">
          {t('adminPages.keyPool.routingHint')}
        </div>
        <div className="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-4 gap-3">
          {([
            { group: 'sonnet', label: 'Sonnet' },
            { group: 'haiku', label: 'Haiku' },
            { group: 'opus', label: 'Opus' },
            { group: 'gpt', label: 'GPT' },
          ] as Array<{ group: ModelGroup; label: string }>).map(({ group, label }) => (
            <div key={group} className="border border-deepseek-border rounded-lg p-3">
              <div className="text-xs font-medium text-deepseek-text mb-2">{label}</div>
              <input
                value={upstreamRoutes[group]?.base_url || ''}
                onChange={e => updateRoute(group, { base_url: e.target.value })}
                placeholder="https://api.example.com"
                className="mb-2 field-control text-xs"
              />
              <select
                value={upstreamRoutes[group]?.preferred_key_id ?? ''}
                onChange={e => handleRouteKeyChange(group, e.target.value)}
                className="field-control text-xs"
              >
                <option value="">{t('adminPages.keyPool.byWeight')}</option>
                {keys
                  .filter(k => !upstreamRoutes[group]?.base_url || k.base_url === upstreamRoutes[group]?.base_url)
                  .map(k => (
                    <option key={k.id} value={k.id}>
                      {t(k.enabled ? 'adminPages.keyPool.routeKey' : 'adminPages.keyPool.disabledKey', {
                        id: k.id, name: k.relay_name || k.note || k.api_key,
                      })}
                    </option>
                  ))}
              </select>
            </div>
          ))}
        </div>
      </div>

      {(showAdd || editId !== null) && (
        <div className="mb-6 surface-card p-5">
          <h3 className="text-sm font-medium text-deepseek-text mb-3">{editId !== null ? t('adminPages.keyPool.edit') : t('adminPages.keyPool.add')}</h3>
          <div className="grid grid-cols-2 gap-3">
            {editId === null && (
              <input placeholder={t('adminPages.keyPool.apiKeyPlaceholder')} value={form.api_key} onChange={e => setForm({...form, api_key: e.target.value})}
                className="col-span-2 field-control" />
            )}
            <input placeholder={t('adminPages.keyPool.urlPlaceholder')} value={form.base_url} onChange={e => setForm({...form, base_url: e.target.value})}
              className="col-span-2 field-control" />
            <input placeholder={t('adminPages.keyPool.relayName')} value={form.relay_name} onChange={e => setForm({...form, relay_name: e.target.value})}
              className="field-control" />
            <input placeholder={t('adminPages.keyPool.relayUrl')} value={form.relay_url} onChange={e => setForm({...form, relay_url: e.target.value})}
              className="field-control" />
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.keyPool.limit')} <span className="text-deepseek-textSecondary">({t('adminPages.keyPool.limitHint')})</span></label>
              <input type="number" value={form.max_concurrency} onChange={e => setForm({...form, max_concurrency: Number(e.target.value)})}
                className="field-control" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.keyPool.priority')} <span className="text-deepseek-textSecondary">({t('adminPages.keyPool.priorityHint')})</span></label>
              <input type="number" value={form.priority} onChange={e => setForm({...form, priority: Number(e.target.value)})}
                className="field-control" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.keyPool.weight')} <span className="text-deepseek-textSecondary">({t('adminPages.keyPool.weightHint')})</span></label>
              <input type="number" value={form.weight} onChange={e => setForm({...form, weight: Number(e.target.value)})}
                className="field-control" />
            </div>
            <input placeholder={t('adminPages.keyPool.note')} value={form.note} onChange={e => setForm({...form, note: e.target.value})}
              className="field-control" />
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.keyPool.groupMultiplier')} <span className="text-deepseek-textSecondary">({t('adminPages.keyPool.multiplierHint')})</span></label>
              <input type="number" step="0.1" value={form.group_multiplier} onChange={e => setForm({...form, group_multiplier: Number(e.target.value)})}
                className="field-control" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.keyPool.unitRate')} <span className="text-deepseek-textSecondary">({t('adminPages.keyPool.rateHint')})</span></label>
              <input type="number" step="0.01" value={form.charge_rate} onChange={e => setForm({...form, charge_rate: Number(e.target.value)})}
                className="field-control" />
            </div>
          </div>
          <div className="flex gap-2 mt-3">
            <button onClick={editId !== null ? handleUpdate : handleAdd} disabled={loading}
              className="btn btn-primary">
              <Check size={14} /> {loading ? t('projectDialogs.saving') : t('adminPages.keyPool.save')}
            </button>
            <button onClick={() => { setShowAdd(false); setEditId(null); }}
              className="btn btn-secondary">
              <X size={14} /> {t('common.cancel')}
            </button>
          </div>
        </div>
      )}

      <div className="surface-card overflow-hidden">
        <table className="w-full text-sm">
          <thead className="bg-deepseek-bg border-b border-deepseek-border">
            <tr>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('trace.status')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('providerSettings.apiKey')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.relay')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.concurrency')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.chargeRate')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.multiplier')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.effectiveRate')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.todayUsage')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.errors')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.announcements.actions')}</th>
            </tr>
          </thead>
          <tbody>
            {keys.length === 0 && (
              <tr><td colSpan={9} className="px-4 py-8 text-center text-deepseek-textSecondary">{t('adminPages.keyPool.empty')}</td></tr>
            )}
            {keys.map(k => (
              <tr key={k.id} className={`border-b border-deepseek-border ${!k.enabled ? 'opacity-50' : ''}`}>
                <td className="px-4 py-3">
                  <div className="flex items-center gap-2">
                    <StatusDot status={k.health_status} />
                    <span className="text-xs text-deepseek-textSecondary">{k.enabled ? t('agentView.enabled') : t('agentView.disabled')}</span>
                  </div>
                </td>
                <td className="px-4 py-3 font-mono text-xs text-deepseek-textSecondary">{k.api_key}</td>
                <td className="px-4 py-3 text-deepseek-textSecondary">{k.relay_name || '-'}</td>
                <td className="px-4 py-3">
                  <span className="text-blue-600 font-medium">{getConcurrency(k.id)}</span>
                  <span className="text-deepseek-textSecondary">/{k.max_concurrency}</span>
                </td>
                <td className="px-4 py-3 text-deepseek-textSecondary">{t('adminPages.dashboard.yuan', { amount: (k.charge_rate || 0).toFixed(2) })}</td>
                <td className="px-4 py-3 text-xs text-deepseek-textSecondary">{t('adminPages.keyPool.times', { value: k.group_multiplier || 1.0 })}</td>
                <td className="px-4 py-3 text-xs text-deepseek-textSecondary">{t('adminPages.dashboard.yuan', { amount: ((k.charge_rate || 0) * (k.group_multiplier || 1)).toFixed(2) })}</td>
                <td className="px-4 py-3 text-xs text-deepseek-textSecondary">
                  {t('adminPages.keyPool.usage', { input: ((k.daily_tokens_input || 0) / 1000).toFixed(1), output: ((k.daily_tokens_output || 0) / 1000).toFixed(1) })}
                </td>
                <td className="px-4 py-3">
                  {k.consecutive_errors > 0 ? (
                    <span className="text-red-500 text-xs" title={k.last_error || ''}>{k.consecutive_errors}</span>
                  ) : <span className="text-green-500 text-xs">{t('adminPages.keyPool.noErrors')}</span>}
                </td>
                <td className="px-4 py-3">
                  <div className="flex items-center gap-1">
                    <button onClick={() => startEdit(k)} className="p-1.5 text-deepseek-textSecondary hover:text-blue-500 rounded" title={t('sidebar.edit')}>
                      <Edit2 size={14} />
                    </button>
                    <button onClick={() => handleToggle(k.id)} className="p-1.5 text-deepseek-textSecondary hover:text-yellow-500 rounded" title={k.enabled ? t('tasks.disable') : t('tasks.enable')}>
                      <Power size={14} />
                    </button>
                    <button onClick={() => handleDelete(k.id)} className="p-1.5 text-deepseek-textSecondary hover:text-red-500 rounded" title={t('common.delete')}>
                      <Trash2 size={14} />
                    </button>
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {/* Recharge Modal */}
      {showRecharge && (
        <div className="fixed inset-0 bg-black/30 flex items-center justify-center z-50" onClick={() => setShowRecharge(false)}>
          <div className="surface-card p-6 w-[480px] max-h-[80vh] overflow-y-auto" onClick={e => e.stopPropagation()}>
            <h3 className="text-sm font-medium text-deepseek-text mb-4">{t('adminPages.keyPool.addRecharge')}</h3>
            <div className="space-y-3">
              <div>
                <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.keyPool.amount')}</label>
                <input type="number" step="0.01" placeholder={t('adminPages.keyPool.exampleAmount')} value={rechargeForm.amount_cny}
                  onChange={e => setRechargeForm({...rechargeForm, amount_cny: e.target.value})}
                  className="field-control" />
              </div>
              <div>
                <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.keyPool.chooseKeys')}</label>
                <div className="max-h-32 overflow-y-auto border border-deepseek-border rounded-lg p-2 space-y-1">
                  {keys.map(k => (
                    <label key={k.id} className="flex items-center gap-2 text-xs text-deepseek-textSecondary cursor-pointer hover:bg-deepseek-hover px-1 py-0.5 rounded">
                      <input type="checkbox" checked={rechargeForm.key_ids.includes(k.id)}
                        onChange={e => {
                          const ids = e.target.checked
                            ? [...rechargeForm.key_ids, k.id]
                            : rechargeForm.key_ids.filter(id => id !== k.id);
                          setRechargeForm({...rechargeForm, key_ids: ids});
                        }} />
                      {t('adminPages.keyPool.linkedKey', { name: k.note || k.relay_name || k.api_key, id: k.id })}
                    </label>
                  ))}
                </div>
              </div>
              <div>
                <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.keyPool.note')}</label>
                <input placeholder={t('adminPages.keyPool.optionalNote')} value={rechargeForm.remark}
                  onChange={e => setRechargeForm({...rechargeForm, remark: e.target.value})}
                  className="field-control" />
              </div>
            </div>
            <div className="flex gap-2 mt-4">
              <button onClick={async () => {
                if (!rechargeForm.amount_cny) { setError(t('adminPages.keyPool.amountRequired')); return; }
                try {
                  await addRecharge({ amount_cny: parseFloat(rechargeForm.amount_cny), key_ids: rechargeForm.key_ids, remark: rechargeForm.remark });
                  setShowRecharge(false);
                  if (showRechargeList) getRecharges().then(setRecharges).catch(() => {});
                } catch (e: unknown) { setError(getErrorMessage(e, '') || t('adminPages.keyPool.rechargeError')); }
              }} className="btn btn-primary">
                <Check size={14} /> {t('adminPages.keyPool.saveRecharge')}
              </button>
              <button onClick={() => setShowRecharge(false)}
                className="btn btn-secondary">
                <X size={14} /> {t('common.cancel')}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Recharge Records */}
      <div className="mt-6">
        <button onClick={() => {
          setShowRechargeList(!showRechargeList);
          if (!showRechargeList) getRecharges().then(setRecharges).catch(() => {});
        }} className="flex items-center gap-1.5 text-sm text-deepseek-textSecondary hover:text-deepseek-text">
          {showRechargeList ? <ChevronUp size={14} /> : <ChevronDown size={14} />}
          {t('adminPages.keyPool.records', { count: recharges.length })}
        </button>
        {showRechargeList && (
          <div className="mt-3 surface-card overflow-hidden">
            <table className="w-full text-sm">
              <thead className="bg-deepseek-bg border-b border-deepseek-border">
                <tr>
                  <th className="px-4 py-2 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.time')}</th>
                  <th className="px-4 py-2 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.amountColumn')}</th>
                  <th className="px-4 py-2 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.linkedKeys')}</th>
                  <th className="px-4 py-2 text-left text-deepseek-textSecondary font-medium">{t('adminPages.keyPool.note')}</th>
                  <th className="px-4 py-2 text-left text-deepseek-textSecondary font-medium">{t('adminPages.announcements.actions')}</th>
                </tr>
              </thead>
              <tbody>
                {recharges.length === 0 && (
                  <tr><td colSpan={5} className="px-4 py-4 text-center text-deepseek-textSecondary">{t('adminPages.keyPool.emptyRecords')}</td></tr>
                )}
                {recharges.map((r: any) => (
                  <tr key={r.id} className="border-b border-deepseek-border">
                    <td className="px-4 py-2 text-deepseek-textSecondary">{r.created_at?.slice(0, 16)}</td>
                    <td className="px-4 py-2 text-emerald-600 font-medium">{t('adminPages.dashboard.yuan', { amount: r.amount_cny?.toFixed(2) ?? '' })}</td>
                    <td className="px-4 py-2 text-deepseek-textSecondary text-xs">{(() => { try { const ids = JSON.parse(r.key_ids); return ids.length ? ids.join(', ') : '-'; } catch { return '-'; } })()}</td>
                    <td className="px-4 py-2 text-deepseek-textSecondary">{r.remark || '-'}</td>
                    <td className="px-4 py-2">
                      <button onClick={async () => {
                        if (!confirm(t('adminPages.keyPool.deleteRecord'))) return;
                        try { await deleteRecharge(r.id); setRecharges(prev => prev.filter((x: any) => x.id !== r.id)); } catch (e: unknown) { setError(getErrorMessage(e, '') || t('adminPages.keyPool.deleteRechargeError')); }
                      }} aria-label={t('adminPages.keyPool.removeRecord')} className="btn-icon btn-icon-danger"><Trash2 size={13} /></button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </div>
  );
}
