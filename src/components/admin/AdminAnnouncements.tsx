import { useI18n } from '../../hooks/useI18n';
import { getErrorMessage } from '../../utils/errorHelpers';
import React, { useCallback, useEffect, useState } from 'react';
import {
  getAnnouncements,
  addAnnouncement,
  updateAnnouncement,
  deleteAnnouncement,
  toggleAnnouncement,
} from '../../adminApi';
import { Plus, RefreshCw, Edit2, Trash2, Power, Check, X } from 'lucide-react';

interface Announcement {
  id: number;
  title: string;
  content: string;
  is_active: number;
  read_count: number;
  created_at: string;
  updated_at: string;
}

const EMPTY_FORM = {
  title: '',
  content: '',
  is_active: true,
};

export default function AdminAnnouncements() {
  const { t } = useI18n();
  const [announcements, setAnnouncements] = useState<Announcement[]>([]);
  const [showForm, setShowForm] = useState(false);
  const [editId, setEditId] = useState<number | null>(null);
  const [form, setForm] = useState(EMPTY_FORM);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  const load = useCallback(async () => {
    try {
      setAnnouncements(await getAnnouncements());
    } catch (e: unknown) {
      setError(getErrorMessage(e, ''));
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  const resetForm = () => {
    setShowForm(false);
    setEditId(null);
    setForm(EMPTY_FORM);
  };

  const handleSave = async () => {
    if (!form.title.trim()) {
      setError(t('adminPages.announcements.requiredTitle'));
      return;
    }
    if (!form.content.trim()) {
      setError(t('adminPages.announcements.requiredBody'));
      return;
    }

    setLoading(true);
    try {
      const payload = {
        title: form.title.trim(),
        content: form.content.trim(),
        is_active: form.is_active ? 1 : 0,
      };

      if (editId !== null) {
        await updateAnnouncement(editId, payload);
      } else {
        await addAnnouncement(payload);
      }

      resetForm();
      await load();
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || t('adminPages.announcements.saveError'));
    } finally {
      setLoading(false);
    }
  };

  const handleDelete = async (id: number) => {
    if (!confirm(t('adminPages.announcements.confirmDelete'))) return;
    try {
      await deleteAnnouncement(id);
      await load();
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || t('adminPages.announcements.deleteError'));
    }
  };

  const handleToggle = async (id: number) => {
    try {
      await toggleAnnouncement(id);
      await load();
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || t('adminPages.announcements.publishError'));
    }
  };

  const startEdit = (item: Announcement) => {
    setEditId(item.id);
    setShowForm(true);
    setForm({
      title: item.title || '',
      content: item.content || '',
      is_active: !!item.is_active,
    });
  };

  return (
    <div className="p-8">
      <div className="flex items-center justify-between mb-6">
        <div>
          <h2 className="text-xl font-semibold text-deepseek-text">{t('adminPages.announcements.title')}</h2>
          <p className="text-sm text-deepseek-textSecondary mt-1">{t('adminPages.announcements.intro')}</p>
        </div>
        <div className="flex gap-2">
          <button
            onClick={load}
            className="btn btn-secondary"
          >
            <RefreshCw size={14} /> {t('customize.refresh')}
          </button>
          <button
            onClick={() => { setShowForm(true); setEditId(null); setForm(EMPTY_FORM); }}
            className="btn btn-primary"
          >
            <Plus size={14} /> {t('adminPages.announcements.add')}
          </button>
        </div>
      </div>

      {error !== null && (
        <div role="alert" className="mb-4 alert-danger">
          {error || t('adminPages.announcements.loadError')}
          <button onClick={() => setError(null)} className="btn btn-secondary btn-sm ml-2">{t('common.close')}</button>
        </div>
      )}

      {showForm && (
        <div className="mb-6 surface-card p-5">
          <h3 className="text-sm font-medium text-deepseek-text mb-3">{editId !== null ? t('adminPages.announcements.edit') : t('adminPages.announcements.add')}</h3>
          <div className="space-y-3">
            <input
              placeholder={t('adminPages.announcements.titlePlaceholder')}
              value={form.title}
              onChange={e => setForm({ ...form, title: e.target.value })}
              className="field-control"
            />
            <textarea
              placeholder={t('adminPages.announcements.bodyPlaceholder')}
              value={form.content}
              onChange={e => setForm({ ...form, content: e.target.value })}
              rows={8}
              className="field-control h-auto py-2 resize-y"
            />
            <label className="inline-flex items-center gap-2 text-sm text-deepseek-textSecondary">
              <input
                type="checkbox"
                checked={form.is_active}
                onChange={e => setForm({ ...form, is_active: e.target.checked })}
              />
              {t('adminPages.announcements.publishOnSave')}
            </label>
          </div>
          <div className="flex gap-2 mt-4">
            <button
              onClick={handleSave}
              disabled={loading}
              className="btn btn-primary"
            >
              <Check size={14} /> {loading ? t('projectDialogs.saving') : t('adminPages.announcements.save')}
            </button>
            <button
              onClick={resetForm}
              className="btn btn-secondary"
            >
              <X size={14} /> {t('common.cancel')}
            </button>
          </div>
        </div>
      )}

      <div className="surface-card overflow-hidden">
        <table className="w-full text-sm">
          <thead className="bg-deepseek-bg border-b border-deepseek-border">
            <tr>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('shell.announcement')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('trace.status')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.announcements.readers')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('settings.createdAt')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.announcements.actions')}</th>
            </tr>
          </thead>
          <tbody>
            {announcements.length === 0 && (
              <tr>
                <td colSpan={5} className="px-4 py-8 text-center text-deepseek-textSecondary">{t('adminPages.announcements.empty')}</td>
              </tr>
            )}
            {announcements.map(item => (
              <tr key={item.id} className={`border-b border-deepseek-border ${!item.is_active ? 'opacity-60' : ''}`}>
                <td className="px-4 py-3">
                  <div className="font-medium text-deepseek-text">{item.title}</div>
                  <div className="text-xs text-deepseek-textSecondary mt-1 whitespace-pre-wrap break-words">
                    {item.content.length > 160 ? `${item.content.slice(0, 160)}...` : item.content}
                  </div>
                </td>
                <td className="px-4 py-3">
                  <span className={`text-xs px-2 py-0.5 rounded-full ${item.is_active ? 'bg-green-100 text-green-600' : 'bg-deepseek-hover text-deepseek-textSecondary'}`}>
                    {item.is_active ? t('adminPages.announcements.published') : t('adminPages.announcements.unpublished')}
                  </span>
                </td>
                <td className="px-4 py-3 text-deepseek-textSecondary">{item.read_count || 0}</td>
                <td className="px-4 py-3 text-xs text-deepseek-textSecondary">{item.created_at?.slice(0, 16).replace('T', ' ')}</td>
                <td className="px-4 py-3">
                  <div className="flex items-center gap-1">
                    <button
                      onClick={() => startEdit(item)}
                      className="p-1.5 text-deepseek-textSecondary hover:text-blue-500 rounded"
                      title={t('sidebar.edit')}
                    >
                      <Edit2 size={14} />
                    </button>
                    <button
                      onClick={() => handleToggle(item.id)}
                      className="p-1.5 text-deepseek-textSecondary hover:text-yellow-500 rounded"
                      title={item.is_active ? t('adminPages.announcements.unpublish') : t('adminPages.announcements.publish')}
                    >
                      <Power size={14} />
                    </button>
                    <button
                      onClick={() => handleDelete(item.id)}
                      className="p-1.5 text-deepseek-textSecondary hover:text-red-500 rounded"
                      title={t('common.delete')}
                    >
                      <Trash2 size={14} />
                    </button>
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
