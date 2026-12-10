import { getErrorMessage } from '../../utils/errorHelpers';
import { useI18n } from '../../hooks/useI18n';
import React, { useEffect, useState, useCallback } from 'react';
import {
  getModels,
  addModel,
  updateModel,
  deleteModel,
  getCommonModelsConfig,
  updateCommonModelsConfig,
} from '../../adminApi';
import { Plus, Trash2, Edit2, X, Check, RefreshCw } from 'lucide-react';

interface Model {
  id: string;
  name: string;
  model_multiplier: number;
  output_multiplier: number;
  cache_read_multiplier: number;
  cache_creation_multiplier: number;
  enabled: number;
  common_order: number | null;
  created_at: string;
}

const EMPTY_FORM = {
  id: '', name: '', model_multiplier: 1.0, output_multiplier: 5.0,
  cache_read_multiplier: 0.1, cache_creation_multiplier: 2.0,
};

export default function AdminModels() {
  const { t } = useI18n();
  const [models, setModels] = useState<Model[]>([]);
  const [showForm, setShowForm] = useState(false);
  const [editId, setEditId] = useState<string | null>(null);
  const [form, setForm] = useState(EMPTY_FORM);
  const [error, setError] = useState<string | { key: string }>('');
  const [loading, setLoading] = useState(false);
  const [commonIds, setCommonIds] = useState<string[]>(['', '', '']);
  const [commonSaving, setCommonSaving] = useState(false);
  const [supportsCommonApi, setSupportsCommonApi] = useState(true);

  const deriveCommonIds = useCallback((list: Model[]) => {
    const sorted = [...list].sort((a, b) => {
      const aOrder = a.common_order == null ? 999 : a.common_order;
      const bOrder = b.common_order == null ? 999 : b.common_order;
      if (aOrder !== bOrder) return aOrder - bOrder;
      const aCreated = a.created_at ? new Date(a.created_at).getTime() : 0;
      const bCreated = b.created_at ? new Date(b.created_at).getTime() : 0;
      return aCreated - bCreated;
    });
    const picked: string[] = [];
    for (const m of sorted) {
      if (!picked.includes(m.id)) picked.push(m.id);
      if (picked.length >= 3) break;
    }
    while (picked.length < 3) picked.push('');
    return picked;
  }, []);

  const load = useCallback(async () => {
    setError('');
    try {
      const modelList = await getModels();
      setModels(modelList || []);
      try {
        const commonCfg = await getCommonModelsConfig();
        const ids = (commonCfg?.model_ids || []).slice(0, 3);
        while (ids.length < 3) ids.push('');
        setCommonIds(ids);
        setSupportsCommonApi(true);
      } catch (e: unknown) {
        const msg = getErrorMessage(e, '');
        if (msg.includes('404')) {
          setCommonIds(deriveCommonIds(modelList || []));
          setSupportsCommonApi(false);
          setError({ key: 'adminPages.models.unsupported' });
        } else {
          throw e;
        }
      }
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'adminPages.models.loadError' });
    }
  }, [deriveCommonIds]);

  useEffect(() => { load(); }, [load]);

  const handleSave = async () => {
    if (!form.id || !form.name) { setError({ key: 'adminPages.models.required' }); return; }
    setLoading(true);
    try {
      if (editId !== null) {
        await updateModel(editId, {
          name: form.name,
          model_multiplier: form.model_multiplier,
          output_multiplier: form.output_multiplier,
          cache_read_multiplier: form.cache_read_multiplier,
          cache_creation_multiplier: form.cache_creation_multiplier,
        });
      } else {
        await addModel(form);
      }
      setShowForm(false);
      setEditId(null);
      setForm(EMPTY_FORM);
      await load();
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'adminPages.models.saveError' });
    }
    setLoading(false);
  };

  const handleDelete = async (id: string) => {
    if (!confirm(t('adminPages.models.confirmDelete'))) return;
    try {
      await deleteModel(id);
      await load();
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'adminPages.models.deleteError' });
    }
  };

  const handleToggleSupply = async (m: Model) => {
    try {
      await updateModel(m.id, { enabled: m.enabled ? 0 : 1 });
      await load();
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'adminPages.models.supplyError' });
    }
  };

  const handleSaveCommon = async () => {
    if (!supportsCommonApi) {
      setError({ key: 'adminPages.models.unsupported' });
      return;
    }
    const ids = commonIds.map(x => x.trim());
    if (ids.some(x => !x)) {
      setError({ key: 'adminPages.models.chooseThree' });
      return;
    }
    if (new Set(ids).size !== ids.length) {
      setError({ key: 'adminPages.models.distinct' });
      return;
    }
    setCommonSaving(true);
    try {
      await updateCommonModelsConfig(ids);
      await load();
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'adminPages.models.commonError' });
    }
    setCommonSaving(false);
  };

  const startEdit = (m: Model) => {
    setEditId(m.id);
    setShowForm(true);
    setForm({
      id: m.id,
      name: m.name,
      model_multiplier: m.model_multiplier,
      output_multiplier: m.output_multiplier,
      cache_read_multiplier: m.cache_read_multiplier,
      cache_creation_multiplier: m.cache_creation_multiplier,
    });
  };

  const commonLabel = (order: number | null) => {
    return order === 1 || order === 2 || order === 3 ? t('adminPages.models.position', { position: order }) : '';
  };

  return (
    <div className="p-8">
      <div className="flex items-center justify-between mb-6">
        <h2 className="text-xl font-semibold text-deepseek-text">{t('models.title')}</h2>
        <div className="flex gap-2">
          <button onClick={load} className="btn btn-secondary gap-1.5">
            <RefreshCw size={14} /> {t('customize.refresh')}
          </button>
          <button onClick={() => { setShowForm(true); setEditId(null); setForm(EMPTY_FORM); }}
            className="btn btn-primary gap-1.5">
            <Plus size={14} /> {t('customize.addModel')}
          </button>
        </div>
      </div>

      {error && (
        <div className="mb-4 p-3 bg-red-50 border border-red-200 rounded-lg text-sm text-red-600">
          {typeof error === 'string' ? error : t(error.key)}
          <button onClick={() => setError('')} className="btn btn-secondary ml-2">{t('common.close')}</button>
        </div>
      )}

      <div className="mb-6 surface-card border border-deepseek-border rounded-xl p-5">
        <h3 className="text-sm font-medium text-deepseek-text mb-3">{t('adminPages.models.homeModels')}</h3>
        <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
          {[0, 1, 2].map(idx => (
            <div key={idx}>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.models.position', { position: idx + 1 })}</label>
              <select
                value={commonIds[idx] || ''}
                onChange={e => {
                  const next = [...commonIds];
                  next[idx] = e.target.value;
                  setCommonIds(next);
                }}
                className="field-control w-full text-sm"
              >
                <option value="">{t('adminPages.models.select')}</option>
                {models.map(m => (
                  <option key={m.id} value={m.id}>
                    {t(m.enabled ? 'adminPages.models.option' : 'adminPages.models.unavailableOption', { name: m.name, id: m.id })}
                  </option>
                ))}
              </select>
            </div>
          ))}
        </div>
        <div className="mt-3">
          <button
            onClick={handleSaveCommon}
            disabled={commonSaving || !supportsCommonApi}
            className="btn btn-primary disabled:opacity-50"
          >
            {commonSaving ? t('sidebar.saving') : (supportsCommonApi ? t('adminPages.models.saveHome') : t('adminPages.models.updateServer'))}
          </button>
        </div>
      </div>

      {showForm && (
        <div className="mb-6 surface-card border border-deepseek-border rounded-xl p-5">
          <h3 className="text-sm font-medium text-deepseek-text mb-3">{editId !== null ? t('adminPages.models.edit') : t('customize.addModel')}</h3>
          <div className="grid grid-cols-2 gap-3">
            <div className="col-span-2">
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.models.idRequired')}</label>
              <input placeholder="claude-opus-4-6" value={form.id} disabled={editId !== null}
                onChange={e => setForm({ ...form, id: e.target.value })}
                className="field-control w-full disabled:bg-deepseek-bg text-sm" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.models.nameRequired')}</label>
              <input placeholder="Opus 4.6" value={form.name} onChange={e => setForm({ ...form, name: e.target.value })}
                className="field-control w-full text-sm" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.models.modelMultiplier')}</label>
              <input type="number" step="0.1" value={form.model_multiplier} onChange={e => setForm({ ...form, model_multiplier: Number(e.target.value) })}
                className="field-control w-full text-sm" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.models.outputMultiplier')}</label>
              <input type="number" step="0.1" value={form.output_multiplier} onChange={e => setForm({ ...form, output_multiplier: Number(e.target.value) })}
                className="field-control w-full text-sm" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.models.readMultiplier')}</label>
              <input type="number" step="0.01" value={form.cache_read_multiplier} onChange={e => setForm({ ...form, cache_read_multiplier: Number(e.target.value) })}
                className="field-control w-full text-sm" />
            </div>
            <div>
              <label className="block text-xs text-deepseek-textSecondary mb-1">{t('adminPages.models.writeMultiplier')}</label>
              <input type="number" step="0.1" value={form.cache_creation_multiplier} onChange={e => setForm({ ...form, cache_creation_multiplier: Number(e.target.value) })}
                className="field-control w-full text-sm" />
            </div>
          </div>
          <div className="flex gap-2 mt-3">
            <button onClick={handleSave} disabled={loading}
              className="btn btn-primary gap-1.5 disabled:opacity-50">
              <Check size={14} /> {loading ? t('sidebar.saving') : t('adminPages.models.save')}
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
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('customize.modelId')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('customize.name')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.models.modelMultiplier')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.models.outputMultiplier')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('trace.cacheRead')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.models.cacheCreation')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.models.availability')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.announcements.actions')}</th>
            </tr>
          </thead>
          <tbody>
            {models.length === 0 && (
              <tr><td colSpan={8} className="px-4 py-8 text-center text-deepseek-textSecondary">{t('adminPages.models.empty')}</td></tr>
            )}
            {models.map(m => (
              <tr key={m.id} className={`border-b border-deepseek-border ${!m.enabled ? 'opacity-60' : ''}`}>
                <td className="px-4 py-3 font-mono text-xs text-gray-600">
                  {m.id}
                  {m.common_order != null && (
                    <span className="ml-2 text-[10px] px-1.5 py-0.5 rounded bg-indigo-100 text-indigo-600">
                      {commonLabel(m.common_order)}
                    </span>
                  )}
                </td>
                <td className="px-4 py-3 text-gray-800">{m.name}</td>
                <td className="px-4 py-3 text-gray-600">{m.model_multiplier}</td>
                <td className="px-4 py-3 text-gray-600">{m.output_multiplier}</td>
                <td className="px-4 py-3 text-gray-600">{m.cache_read_multiplier}</td>
                <td className="px-4 py-3 text-gray-600">{m.cache_creation_multiplier}</td>
                <td className="px-4 py-3">
                  <span
                    className={`text-xs px-2 py-0.5 rounded-full cursor-pointer ${m.enabled ? 'bg-green-100 text-green-600' : 'bg-deepseek-bg text-deepseek-textSecondary'}`}
                    onClick={() => handleToggleSupply(m)}
                  >
                    {m.enabled ? t('customize.available') : t('general.modelUnavailable')}
                  </span>
                </td>
                <td className="px-4 py-3">
                  <div className="flex items-center gap-1">
                    <button onClick={() => startEdit(m)} className="btn btn-secondary p-1.5 hover:text-blue-500" title={t('sidebar.edit')}><Edit2 size={14} /></button>
                    <button onClick={() => handleDelete(m.id)} className="btn btn-secondary p-1.5 hover:text-red-500" title={t('common.delete')}><Trash2 size={14} /></button>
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
