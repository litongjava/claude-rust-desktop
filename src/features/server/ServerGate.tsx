import React, { useCallback, useEffect, useState } from 'react';
import {
  connectionMode, isMobileApp, isTauriApp, loginToServer, onLoginRequired, savedServerUrl, serverAuthStatus,
  ServerLoginError, signInToServer, switchToLocalEngine, waitForApiReady,
  type ServerAuthStatus, type ServerLoginCode,
} from '../../services/bridgeConnection';
import { useI18n } from '../../hooks/useI18n';
import DeepSeekCodeLogo from '../../components/DeepSeekCodeLogo';

type GateState =
  | { kind: 'connecting' }
  | { kind: 'ready' }
  | { kind: 'login'; askServer: boolean; code: ServerLoginCode; detail?: string };

/**
 * Connects to a dc-server before showing the app in a browser or the mobile app.
 * Desktop, the development proxy and the mobile app's own engine connect on their
 * own and pass straight through; the mobile app can still switch to a server.
 */
export default function ServerGate({ children }: { children: React.ReactNode }) {
  const webMode = connectionMode() === 'web';
  const [state, setState] = useState<GateState>(webMode ? { kind: 'connecting' } : { kind: 'ready' });

  const connect = useCallback(() => {
    setState({ kind: 'connecting' });
    waitForApiReady().then(
      () => setState({ kind: 'ready' }),
      (error: unknown) => setState(loginState(error)),
    );
  }, []);

  useEffect(() => {
    if (!webMode && !isTauriApp) return;
    const unsubscribe = onLoginRequired(error => setState(loginState(error)));
    if (webMode) connect();
    return unsubscribe;
  }, [webMode, connect]);

  if (state.kind === 'ready') return <>{children}</>;
  if (state.kind === 'connecting') return <Centered><ConnectingText /></Centered>;
  return <Centered><ServerLoginForm state={state} onConnected={connect} /></Centered>;
}

function loginState(error: unknown): GateState {
  const code = error instanceof ServerLoginError ? error.code : 'unreachable';
  const askServer = isTauriApp || !!savedServerUrl() || code === 'needsServer'
    || (error as { needsServerUrl?: boolean })?.needsServerUrl === true;
  // The message carries a detail (the server address) only when it differs from the code.
  const detail = error instanceof ServerLoginError && error.message !== error.code ? error.message : undefined;
  return { kind: 'login', askServer, code, detail };
}

function Centered({ children }: { children: React.ReactNode }) {
  return (
    <div className="flex items-center justify-center w-full min-h-screen bg-deepseek-bg px-4 py-8"
      style={{ paddingTop: 'max(2rem, env(safe-area-inset-top))', paddingBottom: 'max(2rem, env(safe-area-inset-bottom))' }}>
      {children}
    </div>
  );
}

function ConnectingText() {
  const { t } = useI18n();
  return <div className="text-deepseek-textSecondary text-[14px]">{t('serverLogin.connecting')}</div>;
}

/** How the form signs in: with an account, by creating one, or with the access token. */
type Mode = 'signIn' | 'register' | 'key';

function initialMode(status: ServerAuthStatus | null): Mode {
  if (!status?.accounts) return 'key';
  return status.has_users === false ? 'register' : 'signIn';
}

function ServerLoginForm({ state, onConnected }: {
  state: Extract<GateState, { kind: 'login' }>;
  onConnected: () => void;
}) {
  const { t } = useI18n();
  const [serverUrl, setServerUrl] = useState(savedServerUrl() || '');
  const [showServer, setShowServer] = useState(state.askServer);
  // `undefined` while asking the server which sign-in it offers.
  const [status, setStatus] = useState<ServerAuthStatus | null | undefined>(undefined);
  const [mode, setMode] = useState<Mode>('signIn');
  const [token, setToken] = useState('');
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<{ code: ServerLoginCode; detail?: string } | null>(
    state.code === 'needsToken' || state.code === 'needsServer' ? null : { code: state.code, detail: state.detail },
  );

  // Ask the server (this page's, or the one typed in) which sign-in it offers.
  const lookUp = useCallback((url?: string) => {
    setStatus(undefined);
    serverAuthStatus(url).then(found => {
      setStatus(found);
      setMode(initialMode(found));
    });
  }, []);
  useEffect(() => {
    if (!showServer || serverUrl.trim()) lookUp(showServer ? serverUrl : undefined);
    else setStatus(null);
    // Only on open; a typed address is looked up when the field loses focus.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const firstAccount = status?.accounts && status.has_users === false;
  const canRegister = !!status?.accounts && (status.registration_open ?? false);
  const keyOffered = !status?.accounts || status.key_login !== false;

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    const url = showServer ? serverUrl : undefined;
    try {
      if (mode === 'key') await loginToServer(token, url);
      else await signInToServer({ username, password }, { register: mode === 'register', serverUrl: url });
      onConnected();
    } catch (cause) {
      setError(cause instanceof ServerLoginError
        ? { code: cause.code, detail: cause.message !== cause.code ? cause.message : undefined }
        : { code: 'failed' });
    } finally {
      setBusy(false);
    }
  };

  const switchTo = (next: Mode) => { setMode(next); setError(null); };
  const title = mode === 'key' ? t('serverLogin.title')
    : firstAccount ? t('serverLogin.firstAccountTitle')
    : mode === 'register' ? t('serverLogin.registerTitle') : t('serverLogin.signInTitle');
  const description = mode === 'key' ? t('serverLogin.description')
    : firstAccount ? t('serverLogin.firstAccountDescription')
    : mode === 'register' ? t('serverLogin.registerDescription') : t('serverLogin.signInDescription');
  const ready = mode === 'key' ? !!token.trim() : !!username.trim() && !!password;
  const input = 'w-full rounded-lg border border-deepseek-border bg-deepseek-input px-3 py-2.5 text-[15px] text-deepseek-text outline-none focus:border-deepseek-accent focus-visible:ring-2 focus-visible:ring-deepseek-accent/30';
  const link = 'w-full text-[13px] text-deepseek-textSecondary underline underline-offset-2 hover:text-deepseek-text';

  return (
    <form onSubmit={submit} className="w-full max-w-sm space-y-4" aria-label={title} aria-busy={status === undefined}>
      <span className="mb-6 block h-9 w-9" aria-hidden="true"><DeepSeekCodeLogo color="var(--bg-deepseek-accent)" /></span>
      <div className="space-y-1">
        <h1 className="text-xl font-semibold text-deepseek-text">{title}</h1>
        <p className="text-[14px] leading-relaxed text-deepseek-textSecondary">{description}</p>
      </div>
      {showServer && (
        <label className="block space-y-1">
          <span className="text-[13px] text-deepseek-textSecondary">{t('serverLogin.serverUrl')}</span>
          <input className={input} type="url" inputMode="url" autoCapitalize="off" autoCorrect="off" required
            placeholder="https://server.example:30085" value={serverUrl} onChange={e => setServerUrl(e.target.value)}
            onBlur={() => { if (serverUrl.trim()) lookUp(serverUrl); }} />
        </label>
      )}
      {mode === 'key' ? (
        <div className="space-y-1">
          <label className="block space-y-1">
            <span className="text-[13px] text-deepseek-textSecondary">{t('serverLogin.token')}</span>
            <input className={input} type="password" autoComplete="current-password" autoCapitalize="off" required
              aria-describedby="server-token-hint" value={token} onChange={e => setToken(e.target.value)} />
          </label>
          <p id="server-token-hint" className="text-[12px] text-deepseek-textSecondary">{t('serverLogin.tokenHint')}</p>
        </div>
      ) : (
        <>
          <div className="space-y-1">
            <label className="block space-y-1">
              <span className="text-[13px] text-deepseek-textSecondary">{t('serverLogin.username')}</span>
              <input className={input} type="text" autoComplete="username" autoCapitalize="off" autoCorrect="off"
                spellCheck={false} required value={username} onChange={e => setUsername(e.target.value)}
                aria-describedby={mode === 'register' ? 'server-username-hint' : undefined} />
            </label>
            {mode === 'register' && (
              <p id="server-username-hint" className="text-[12px] text-deepseek-textSecondary">{t('serverLogin.usernameHint')}</p>
            )}
          </div>
          <div className="space-y-1">
            <label className="block space-y-1">
              <span className="text-[13px] text-deepseek-textSecondary">{t('serverLogin.password')}</span>
              <input className={input} type="password" required value={password} onChange={e => setPassword(e.target.value)}
                autoComplete={mode === 'register' ? 'new-password' : 'current-password'}
                aria-describedby={mode === 'register' ? 'server-password-hint' : undefined} />
            </label>
            {mode === 'register' && (
              <p id="server-password-hint" className="text-[12px] text-deepseek-textSecondary">{t('serverLogin.passwordHint')}</p>
            )}
          </div>
        </>
      )}
      {error && (
        <p role="alert" className="text-[13px] text-danger">
          {t(`serverLogin.errors.${error.code}`)}{error.code === 'unreachable' && error.detail ? ` ${error.detail}` : ''}
        </p>
      )}
      <button type="submit" disabled={busy || !ready || status === undefined}
        className="w-full rounded-lg bg-deepseek-accent px-4 py-2.5 text-[15px] font-medium text-white disabled:opacity-50">
        {busy ? t('serverLogin.connecting')
          : mode === 'register' ? (firstAccount ? t('serverLogin.createAdmin') : t('serverLogin.createAccount'))
          : t('serverLogin.submit')}
      </button>
      {status?.accounts && !firstAccount && mode === 'signIn' && canRegister && (
        <button type="button" className={link} onClick={() => switchTo('register')}>{t('serverLogin.toRegister')}</button>
      )}
      {status?.accounts && !firstAccount && mode === 'register' && (
        <button type="button" className={link} onClick={() => switchTo('signIn')}>{t('serverLogin.toSignIn')}</button>
      )}
      {status?.accounts && mode !== 'key' && keyOffered && (
        <button type="button" className={link} onClick={() => switchTo('key')}>{t('serverLogin.useToken')}</button>
      )}
      {status?.accounts && mode === 'key' && (
        <button type="button" className={link} onClick={() => switchTo(initialMode(status))}>{t('serverLogin.useAccount')}</button>
      )}
      {!showServer && (
        <button type="button" className={link} onClick={() => setShowServer(true)}>
          {t('serverLogin.otherServer')}
        </button>
      )}
      {isTauriApp && (
        <button type="button" className={link}
          onClick={() => { switchToLocalEngine(); window.location.reload(); }}>
          {isMobileApp ? t('serverLogin.useThisPhone') : t('serverLogin.useThisComputer')}
        </button>
      )}
    </form>
  );
}
