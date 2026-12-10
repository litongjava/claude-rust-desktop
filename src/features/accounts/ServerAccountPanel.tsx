import React, { useCallback, useEffect, useState } from 'react';
import { SettingsRow, SettingsSection, Switch } from '../../components/ui';
import { useI18n } from '../../hooks/useI18n';
import { serverAccount, type ServerAuthStatus, type ServerUser } from '../../services/bridgeConnection';
import {
  AccountError, changeOwnPassword, createAccount, listAccounts, registrationOpen, setRegistrationOpen, updateAccount,
} from './accountsApi';

/** Account settings on a dc-server with user accounts; nothing elsewhere. */
export default function ServerAccountPanel() {
  const status = serverAccount();
  if (!status?.accounts || !status.authenticated) return null;
  return (
    <div className="animate-fade-in">
      <OwnAccount status={status} />
      {status.admin && <AccountAdmin self={status.user ?? null} />}
    </div>
  );
}

/** The localized message for an account error code. */
function useAccountError() {
  const { t } = useI18n();
  return (error: unknown) => {
    const code = error instanceof AccountError ? error.code : 'failed';
    const key = `accounts.errors.${code}`;
    const text = t(key);
    return text === key ? t('accounts.errors.failed') : text;
  };
}

function OwnAccount({ status }: { status: ServerAuthStatus }) {
  const { t } = useI18n();
  const [editing, setEditing] = useState(false);
  const user = status.user;
  return (
    <SettingsSection title={t('accounts.yourAccount')}>
      {user ? (
        <SettingsRow
          label={user.username}
          description={user.role === 'admin' ? t('accounts.roleAdminHint') : t('accounts.roleMemberHint')}
        >
          {!editing && (
            <button type="button" className="btn btn-secondary" onClick={() => setEditing(true)}>
              {t('accounts.changePassword')}
            </button>
          )}
        </SettingsRow>
      ) : (
        <SettingsRow label={t('accounts.ownerTitle')} description={t('accounts.ownerHint')} />
      )}
      {user && editing && <PasswordForm onDone={() => setEditing(false)} />}
    </SettingsSection>
  );
}

function PasswordForm({ onDone }: { onDone: () => void }) {
  const { t } = useI18n();
  const describe = useAccountError();
  const [current, setCurrent] = useState('');
  const [next, setNext] = useState('');
  const [confirm, setConfirm] = useState('');
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ kind: 'error' | 'done'; text: string } | null>(null);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (next !== confirm) {
      setMessage({ kind: 'error', text: t('accounts.errors.mismatch') });
      return;
    }
    setBusy(true);
    setMessage(null);
    try {
      await changeOwnPassword(current, next);
      setMessage({ kind: 'done', text: t('accounts.passwordChanged') });
      setCurrent(''); setNext(''); setConfirm('');
    } catch (error) {
      setMessage({ kind: 'error', text: describe(error) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <form onSubmit={submit} className="space-y-3 px-4 py-3.5" aria-label={t('accounts.changePassword')}>
      <div className="grid gap-3 sm:grid-cols-3">
        <PasswordField label={t('accounts.currentPassword')} value={current} onChange={setCurrent} autoComplete="current-password" />
        <PasswordField label={t('accounts.newPassword')} value={next} onChange={setNext} autoComplete="new-password" />
        <PasswordField label={t('accounts.confirmPassword')} value={confirm} onChange={setConfirm} autoComplete="new-password" />
      </div>
      <p className="text-[12px] text-deepseek-textSecondary">{t('accounts.passwordRule')}</p>
      {message && (
        <p role={message.kind === 'error' ? 'alert' : 'status'}
          className={`text-[13px] ${message.kind === 'error' ? 'text-danger' : 'text-success'}`}>
          {message.text}
        </p>
      )}
      <div className="flex gap-2">
        <button type="submit" className="btn btn-primary" disabled={busy || !current || !next || !confirm}>
          {t('accounts.savePassword')}
        </button>
        <button type="button" className="btn btn-secondary" onClick={onDone}>{t('accounts.cancel')}</button>
      </div>
    </form>
  );
}

function PasswordField({ label, value, onChange, autoComplete }: {
  label: string; value: string; onChange: (value: string) => void; autoComplete: string;
}) {
  return (
    <label className="block space-y-1">
      <span className="text-[12px] text-deepseek-textSecondary">{label}</span>
      <input type="password" className="field-control w-full" value={value} autoComplete={autoComplete}
        onChange={event => onChange(event.target.value)} />
    </label>
  );
}

function AccountAdmin({ self }: { self: ServerUser | null }) {
  const { t, locale } = useI18n();
  const describe = useAccountError();
  const [users, setUsers] = useState<ServerUser[] | null>(null);
  const [open, setOpen] = useState<boolean | null>(null);
  const [adding, setAdding] = useState(false);
  const [resetting, setResetting] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(() => {
    Promise.all([listAccounts(), registrationOpen()]).then(
      ([found, registration]) => { setUsers(found); setOpen(registration); },
      cause => setError(describe(cause)),
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useEffect(load, [load]);

  const change = async (user: ServerUser, update: { disabled?: boolean; admin?: boolean }) => {
    setError(null);
    try {
      const saved = await updateAccount(user.id, update);
      setUsers(previous => previous?.map(item => item.id === saved.id ? saved : item) ?? null);
    } catch (cause) {
      setError(describe(cause));
    }
  };

  const toggleRegistration = async (next: boolean) => {
    setError(null);
    try { setOpen(await setRegistrationOpen(next)); } catch (cause) { setError(describe(cause)); }
  };

  return (
    <>
      <SettingsSection title={t('accounts.registration')}>
        <SettingsRow label={t('accounts.openRegistration')} description={t('accounts.openRegistrationHint')}>
          <Switch checked={!!open} disabled={open === null} onChange={toggleRegistration}
            aria-label={t('accounts.openRegistration')} />
        </SettingsRow>
      </SettingsSection>
      <SettingsSection
        title={t('accounts.people')}
        description={t('accounts.peopleHint')}
        actions={!adding && (
          <button type="button" className="btn btn-secondary" onClick={() => setAdding(true)}>{t('accounts.addAccount')}</button>
        )}
      >
        {adding && (
          <NewAccountForm
            onCancel={() => setAdding(false)}
            onCreated={user => { setUsers(previous => [...(previous ?? []), user]); setAdding(false); }}
          />
        )}
        {error && <p role="alert" className="px-4 py-3 text-[13px] text-danger">{error}</p>}
        {users === null && !error && (
          <p className="px-4 py-3.5 text-[13px] text-deepseek-textSecondary">{t('accounts.loading')}</p>
        )}
        {users?.map(user => (
          <div key={user.id}>
            <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
              <div className="min-w-0">
                <div className="flex items-center gap-2 text-[13px] font-medium text-deepseek-text">
                  <span className="truncate">{user.username}</span>
                  {self?.id === user.id && <span className="text-[12px] font-normal text-deepseek-textSecondary">{t('accounts.you')}</span>}
                </div>
                <p className="mt-0.5 text-[12px] text-deepseek-textSecondary">
                  {t('accounts.meta', {
                    role: user.disabled ? t('accounts.disabled') : user.role === 'admin' ? t('accounts.admin') : t('accounts.member'),
                    date: new Date(user.created_at).toLocaleDateString(locale),
                  })}
                </p>
              </div>
              <div className="flex flex-wrap gap-1.5">
                <button type="button" className="btn btn-secondary h-8 px-2.5 text-[12px]"
                  onClick={() => change(user, { admin: user.role !== 'admin' })}>
                  {user.role === 'admin' ? t('accounts.removeAdmin') : t('accounts.makeAdmin')}
                </button>
                <button type="button" className="btn btn-secondary h-8 px-2.5 text-[12px]"
                  onClick={() => setResetting(resetting === user.id ? null : user.id)}>
                  {t('accounts.resetPassword')}
                </button>
                {self?.id !== user.id && (
                  <button type="button"
                    className={`btn btn-secondary h-8 px-2.5 text-[12px] ${user.disabled ? '' : 'hover:text-danger'}`}
                    onClick={() => change(user, { disabled: !user.disabled })}>
                    {user.disabled ? t('accounts.enable') : t('accounts.disable')}
                  </button>
                )}
              </div>
            </div>
            {resetting === user.id && <ResetPasswordForm user={user} onDone={() => setResetting(null)} />}
          </div>
        ))}
      </SettingsSection>
    </>
  );
}

function NewAccountForm({ onCreated, onCancel }: { onCreated: (user: ServerUser) => void; onCancel: () => void }) {
  const { t } = useI18n();
  const describe = useAccountError();
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [admin, setAdmin] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      onCreated(await createAccount(username.trim(), password, admin));
    } catch (cause) {
      setError(describe(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form onSubmit={submit} className="space-y-3 px-4 py-3.5" aria-label={t('accounts.addAccount')}>
      <div className="grid gap-3 sm:grid-cols-2">
        <label className="block space-y-1">
          <span className="text-[12px] text-deepseek-textSecondary">{t('serverLogin.username')}</span>
          <input className="field-control w-full" value={username} autoComplete="off" autoCapitalize="off" spellCheck={false}
            onChange={event => setUsername(event.target.value)} />
        </label>
        <PasswordField label={t('accounts.initialPassword')} value={password} onChange={setPassword} autoComplete="new-password" />
      </div>
      <label className="flex items-center gap-2 text-[13px] text-deepseek-text">
        <input type="checkbox" checked={admin} onChange={event => setAdmin(event.target.checked)} />
        {t('accounts.grantAdmin')}
      </label>
      {error && <p role="alert" className="text-[13px] text-danger">{error}</p>}
      <div className="flex gap-2">
        <button type="submit" className="btn btn-primary" disabled={busy || !username.trim() || !password}>{t('accounts.createAccount')}</button>
        <button type="button" className="btn btn-secondary" onClick={onCancel}>{t('accounts.cancel')}</button>
      </div>
    </form>
  );
}

function ResetPasswordForm({ user, onDone }: { user: ServerUser; onDone: () => void }) {
  const { t } = useI18n();
  const describe = useAccountError();
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ kind: 'error' | 'done'; text: string } | null>(null);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setMessage(null);
    try {
      await updateAccount(user.id, { password });
      setPassword('');
      setMessage({ kind: 'done', text: t('accounts.passwordReset', { name: user.username }) });
    } catch (cause) {
      setMessage({ kind: 'error', text: describe(cause) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <form onSubmit={submit} className="flex flex-wrap items-end gap-2 border-t border-deepseek-border bg-deepseek-hover/40 px-4 py-3"
      aria-label={t('accounts.resetPasswordFor', { name: user.username })}>
      <div className="min-w-[220px] flex-1">
        <PasswordField label={t('accounts.resetPasswordFor', { name: user.username })} value={password}
          onChange={setPassword} autoComplete="new-password" />
      </div>
      <button type="submit" className="btn btn-primary" disabled={busy || !password}>{t('accounts.setPassword')}</button>
      <button type="button" className="btn btn-secondary" onClick={onDone}>{t('accounts.cancel')}</button>
      {message && (
        <p role={message.kind === 'error' ? 'alert' : 'status'}
          className={`basis-full text-[13px] ${message.kind === 'error' ? 'text-danger' : 'text-success'}`}>
          {message.text}
        </p>
      )}
    </form>
  );
}
