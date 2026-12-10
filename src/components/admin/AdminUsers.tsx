import { getErrorMessage } from '../../utils/errorHelpers';
import { useI18n } from '../../hooks/useI18n';
import React, { useEffect, useState, useCallback } from 'react';
import { getUsers, banUser, unbanUser, resetUserPassword, adjustUserQuota, setUserRole, getAdminMe } from '../../adminApi';
import { Search, Ban, ShieldCheck, KeyRound, Coins, ChevronLeft, ChevronRight, UserCog } from 'lucide-react';

interface User {
  id: string;
  email: string;
  nickname: string | null;
  role: string;
  plan: string;
  subscription_name: string | null;
  sub_status: string | null;
  sub_expires: string | null;
  sub_token_quota: number | null;
  sub_tokens_used: number | null;
  sub_storage_quota: number | null;
  banned: number;
  token_quota: number;
  token_used: number;
  storage_quota: number;
  storage_used: number;
  created_at: string;
}

export default function AdminUsers() {
  const { t } = useI18n();
  const [users, setUsers] = useState<User[]>([]);
  const [total, setTotal] = useState(0);
  const [page, setPage] = useState(1);
  const [search, setSearch] = useState('');
  const [searchInput, setSearchInput] = useState('');
  const [error, setError] = useState<string | { key: string }>('');
  const [modal, setModal] = useState<{ type: string; user: User } | null>(null);
  const [modalInput, setModalInput] = useState('');
  const [myRole, setMyRole] = useState('admin');
  const limit = 20;

  const load = useCallback(async () => {
    try {
      const params: any = { page, limit };
      if (search) params.search = search;
      const data = await getUsers(params);
      setUsers(data.users);
      setTotal(data.pagination.total);
    } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.users.loadError' }); }
  }, [page, search]);

  useEffect(() => { load(); }, [load]);
  useEffect(() => { getAdminMe().then(d => setMyRole(d.role)).catch(() => {}); }, []);

  const handleSearch = () => { setPage(1); setSearch(searchInput); };

  const handleBan = async (u: User) => {
    if (!confirm(t('adminPages.users.confirmBan', { email: u.email }))) return;
    try { await banUser(u.id); await load(); } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.users.banError' }); }
  };

  const handleUnban = async (u: User) => {
    try { await unbanUser(u.id); await load(); } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.users.unbanError' }); }
  };

  const handleResetPassword = async () => {
    if (!modal || !modalInput || modalInput.length < 6) { setError({ key: 'adminPages.users.passwordRule' }); return; }
    try {
      await resetUserPassword(modal.user.id, modalInput);
      setModal(null); setModalInput('');
    } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.users.passwordError' }); }
  };

  const handleAdjustQuota = async () => {
    if (!modal || !modalInput) return;
    try {
      const quota = parseInt(modalInput, 10);
      if (isNaN(quota) || quota < 0) { setError({ key: 'adminPages.users.quotaRule' }); return; }
      await adjustUserQuota(modal.user.id, { token_quota: quota });
      setModal(null); setModalInput('');
      await load();
    } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.users.quotaError' }); }
  };

  const handleSetRole = async () => {
    if (!modal || !modalInput) return;
    try {
      await setUserRole(modal.user.id, modalInput);
      setModal(null); setModalInput('');
      await load();
    } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'adminPages.users.roleError' }); }
  };

  const totalPages = Math.ceil(total / limit);

  return (
    <div className="p-8">
      <h2 className="text-xl font-semibold text-deepseek-text mb-6">{t('admin.users')}</h2>

      {error && (
        <div className="mb-4 p-3 bg-red-50 border border-red-200 rounded-lg text-sm text-red-600">
          {typeof error === 'string' ? error : t(error.key)}
          <button onClick={() => setError('')} className="btn btn-secondary ml-2">{t('common.close')}</button>
        </div>
      )}

      <div className="flex gap-2 mb-4">
        <div className="relative flex-1 max-w-md">
          <Search size={16} className="absolute left-3 top-1/2 -translate-y-1/2 text-gray-400" />
          <input
            value={searchInput}
            onChange={e => setSearchInput(e.target.value)}
            onKeyDown={e => e.key === 'Enter' && handleSearch()}
            placeholder={t('adminPages.users.searchHint')}
            className="field-control w-full pl-9 text-sm"
          />
        </div>
        <button onClick={handleSearch} className="btn btn-primary">{t('common.search')}</button>
      </div>

      <div className="surface-card border border-deepseek-border rounded-xl overflow-hidden">
        <table className="w-full text-sm">
          <thead className="bg-deepseek-bg border-b border-deepseek-border">
            <tr>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('sidebar.user')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.users.role')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.plans.plan')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('chatChrome.tokenUsage')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('settings.storageLabel')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('trace.status')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.users.registered')}</th>
              <th className="px-4 py-3 text-left text-deepseek-textSecondary font-medium">{t('adminPages.announcements.actions')}</th>
            </tr>
          </thead>
          <tbody>
            {users.length === 0 && (
              <tr><td colSpan={8} className="px-4 py-8 text-center text-deepseek-textSecondary">{t('adminPages.users.empty')}</td></tr>
            )}
            {users.map(u => (
              <tr key={u.id} className="border-b border-deepseek-border">
                <td className="px-4 py-3">
                  <div className="font-medium text-gray-800">{u.nickname || t('adminPages.notSet')}</div>
                  <div className="text-xs text-gray-400">{u.email}</div>
                </td>
                <td className="px-4 py-3">
                  <span className={`text-xs px-2 py-0.5 rounded-full ${
                    u.role === 'superadmin' ? 'bg-red-100 text-red-600' :
                    u.role === 'admin' ? 'bg-purple-100 text-purple-600' : 'bg-deepseek-bg text-deepseek-textSecondary'
                  }`}>
                    {u.role === 'superadmin' ? t('adminPages.users.superadmin') : u.role === 'admin' ? t('accounts.admin') : t('sidebar.user')}
                  </span>
                </td>
                <td className="px-4 py-3">
                  {u.subscription_name ? (
                    <div>
                      <span className="text-xs px-2 py-0.5 rounded-full bg-blue-100 text-blue-600">{u.subscription_name}</span>
                      <div className="text-[10px] text-deepseek-textSecondary mt-0.5">{u.sub_expires ? t('adminPages.users.expires', { date: u.sub_expires.slice(0, 10) }) : t('adminPages.users.noExpiry')}</div>
                    </div>
                  ) : (
                    <span className="text-xs text-deepseek-textSecondary">{t('settings.freeLabel')}</span>
                  )}
                </td>
                <td className="px-4 py-3 text-xs text-gray-500">
                  {(() => {
                    const used = u.sub_token_quota ? (u.sub_tokens_used || 0) : (u.token_used || 0);
                    const quota = u.sub_token_quota || u.token_quota || 0;
                    return t('adminPages.users.usage', {
                      used: t('adminPages.dashboard.usd', { amount: (used / 10000).toFixed(2) }),
                      quota: t('adminPages.dashboard.usd', { amount: (quota / 10000).toFixed(2) }),
                    });
                  })()}
                </td>
                <td className="px-4 py-3 text-xs text-gray-500">
                  {(() => {
                    const quota = u.sub_storage_quota || u.storage_quota || 0;
                    return t('adminPages.users.usage', {
                      used: t('adminPages.plans.megabytes', { value: ((u.storage_used || 0) / 1024 / 1024).toFixed(1) }),
                      quota: t('adminPages.plans.megabytes', { value: (quota / 1024 / 1024).toFixed(0) }),
                    });
                  })()}
                </td>
                <td className="px-4 py-3">
                  {u.banned ? (
                    <span className="text-xs px-2 py-0.5 rounded-full bg-red-100 text-red-600">{t('adminPages.users.banned')}</span>
                  ) : (
                    <span className="text-xs px-2 py-0.5 rounded-full bg-green-100 text-green-600">{t('settings.activeLabel')}</span>
                  )}
                </td>
                <td className="px-4 py-3 text-xs text-gray-400">{u.created_at?.slice(0, 10)}</td>
                <td className="px-4 py-3">
                  <div className="flex items-center gap-1">
                    {u.banned ? (
                      <button onClick={() => handleUnban(u)} className="btn btn-secondary p-1.5 hover:text-green-500" title={t('adminPages.users.unban')}>
                        <ShieldCheck size={14} />
                      </button>
                    ) : (
                      <button onClick={() => handleBan(u)} className="btn btn-secondary p-1.5 hover:text-red-500" title={t('adminPages.users.ban')}>
                        <Ban size={14} />
                      </button>
                    )}
                    <button onClick={() => { setModal({ type: 'password', user: u }); setModalInput(''); }}
                      className="btn btn-secondary p-1.5 hover:text-blue-500" title={t('accounts.resetPassword')}>
                      <KeyRound size={14} />
                    </button>
                    <button onClick={() => { setModal({ type: 'quota', user: u }); setModalInput(String(u.sub_token_quota || u.token_quota)); }}
                      className="btn btn-secondary p-1.5 hover:text-orange-500" title={t('adminPages.users.adjustQuota')}>
                      <Coins size={14} />
                    </button>
                    {myRole === 'superadmin' && u.role !== 'superadmin' && (
                      <button onClick={() => { setModal({ type: 'role', user: u }); setModalInput(u.role || 'user'); }}
                        className="btn btn-secondary p-1.5 hover:text-purple-500" title={t('adminPages.users.changeRole')}>
                        <UserCog size={14} />
                      </button>
                    )}
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {totalPages > 1 && (
        <div className="flex items-center justify-between mt-4">
          <span className="text-sm text-deepseek-textSecondary">{t('adminPages.users.total', { count: total })}</span>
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

      {modal && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40">
          <div className="surface-card rounded-2xl shadow-xl w-[400px] p-6">
            <h3 className="text-base font-semibold text-gray-800 mb-1">
              {modal.type === 'password' ? t('accounts.resetPassword') : modal.type === 'role' ? t('adminPages.users.changeRole') : t('adminPages.users.adjustQuota')}
            </h3>
            <p className="text-sm text-gray-500 mb-4">{modal.user.email}</p>
            {modal.type === 'role' ? (
              <select value={modalInput} onChange={e => setModalInput(e.target.value)}
                className="field-control w-full mb-4 text-sm">
                <option value="user">{t('sidebar.user')}</option>
                <option value="admin">{t('accounts.admin')}</option>
                <option value="superadmin">{t('adminPages.users.superadmin')}</option>
              </select>
            ) : (
              <input
                type={modal.type === 'password' ? 'password' : 'number'}
                value={modalInput}
                onChange={e => setModalInput(e.target.value)}
                placeholder={modal.type === 'password' ? t('adminPages.users.newPassword') : t('adminPages.users.tokenQuota')}
                className="field-control w-full mb-4 text-sm"
              />
            )}
            <div className="flex justify-end gap-3">
              <button onClick={() => setModal(null)} className="btn btn-secondary">{t('common.cancel')}</button>
              <button onClick={modal.type === 'password' ? handleResetPassword : modal.type === 'role' ? handleSetRole : handleAdjustQuota}
                className="btn btn-primary">{modal.type === 'password' ? t('accounts.resetPassword') : modal.type === 'role' ? t('adminPages.users.saveRole') : t('adminPages.users.saveQuota')}</button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
