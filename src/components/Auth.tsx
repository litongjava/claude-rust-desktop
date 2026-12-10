import React, { useState, useEffect } from 'react';
import { useNavigate } from 'react-router-dom';
import { ArrowLeft } from 'lucide-react';
import { login, register, sendCode, forgotPassword, resetPassword, gatewayLogin } from '../api';
import { useSyncStore } from '../stores/useSyncStore';
import { ACCOUNT_SERVICE_URL } from '../services/accountService';
import { hasNativeDesktop } from '../services/bridgeConnection';
import { useI18n } from '../hooks/useI18n';

type View = 'login' | 'register' | 'verify' | 'forgot' | 'reset';

const Auth = () => {
  const navigate = useNavigate();
  const { t } = useI18n();
  const [view, setView] = useState<View>('login');
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [nickname, setNickname] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [code, setCode] = useState('');
  const [error, setError] = useState('');
  const [message, setMessage] = useState('');
  const [loading, setLoading] = useState(false);
  const [countdown, setCountdown] = useState(0);

  useEffect(() => {
    if (countdown <= 0) return;
    const timer = setTimeout(() => setCountdown(countdown - 1), 1000);
    return () => clearTimeout(timer);
  }, [countdown]);

  const getPasswordStrength = (pwd: string): { level: 'weak' | 'medium' | 'strong'; color: string; width: string } | null => {
    if (!pwd) return null;
    const hasLetter = /[a-zA-Z]/.test(pwd);
    const hasNumber = /[0-9]/.test(pwd);
    const hasSpecial = /[^a-zA-Z0-9]/.test(pwd);
    const long = pwd.length >= 12;
    if (pwd.length < 8 || !hasLetter || !hasNumber) return { level: 'weak', color: 'text-red-500', width: '33%' };
    if (long && hasSpecial) return { level: 'strong', color: 'text-green-500', width: '100%' };
    return { level: 'medium', color: 'text-amber-500', width: '66%' };
  };

  const showStrength = (view === 'register' || view === 'reset') && password;
  const strength = showStrength ? getPasswordStrength(password) : null;

  const isTauri = hasNativeDesktop();

  const handleLogin = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(''); setLoading(true);
    try {
      if (isTauri) {
        // Electron app: login via US gateway, get API key for Claude Code SDK
        const data = await gatewayLogin(email, password);
        if (data.api_key) {
          window.location.hash = '#/'; window.location.reload();
        } else {
          setError(t('auth.noApiKey'));
        }
      } else {
        // Web: login via Chengdu backend
        const data = await login(email, password);
        if (data.token) {
          localStorage.setItem('auth_token', data.token);
          localStorage.setItem('user', JSON.stringify(data.user));
          useSyncStore.getState().syncNow();
          window.location.hash = '#/'; window.location.reload();
        }
      }
    } catch (err: any) {
      setError(err.message || t('auth.loginFailed'));
    } finally { setLoading(false); }
  };

  const handleSendCode = async () => {
    if (countdown > 0) return;
    setError(''); setLoading(true);
    try {
      await sendCode(email);
      setCountdown(60);
      setView('verify');
      setMessage(t('auth.codeSentToEmail'));
    } catch (err: any) {
      setError(err.message || t('auth.sendFailed'));
    } finally { setLoading(false); }
  };

  const handleRegisterStep1 = async (e: React.FormEvent) => {
    e.preventDefault();
    if (password.length < 8 || !/[a-zA-Z]/.test(password) || !/[0-9]/.test(password)) {
      setError(t('auth.passwordTooWeak'));
      return;
    }
    if (password !== confirmPassword) {
      setError(t('auth.passwordMismatch'));
      return;
    }
    await handleSendCode();
  };

  const handleRegisterStep2 = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(''); setLoading(true);
    try {
      const data = await register(email, password, nickname, code);
      if (data.token) {
        localStorage.setItem('auth_token', data.token);
        localStorage.setItem('user', JSON.stringify(data.user));
        useSyncStore.getState().syncNow();
        window.location.hash = '#/'; window.location.reload();
      }
    } catch (err: any) {
      setError(err.message || t('auth.registerFailed'));
    } finally { setLoading(false); }
  };

  const handleForgotPassword = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(''); setLoading(true);
    try {
      const data = await forgotPassword(email);
      setMessage(data.message || t('auth.codeSent'));
      setCountdown(60);
      setView('reset');
    } catch (err: any) {
      setError(err.message || t('auth.sendFailed'));
    } finally { setLoading(false); }
  };

  const handleResetPassword = async (e: React.FormEvent) => {
    e.preventDefault();
    if (password.length < 8 || !/[a-zA-Z]/.test(password) || !/[0-9]/.test(password)) {
      setError(t('auth.passwordTooWeak'));
      return;
    }
    if (password !== confirmPassword) {
      setError(t('auth.passwordMismatch'));
      return;
    }
    setError(''); setLoading(true);
    try {
      await resetPassword(email, code, password);
      setMessage(t('auth.resetDone'));
      setView('login');
      setPassword(''); setCode('');
    } catch (err: any) {
      setError(err.message || t('auth.resetFailed'));
    } finally { setLoading(false); }
  };

  const switchView = (v: View) => {
    setView(v); setError(''); setMessage(''); setCode(''); setConfirmPassword('');
  };

  const inputClass = "field-control w-full";
  const btnClass = "btn btn-primary w-full justify-center py-2.5";
  const labelClass = "mb-1 block text-sm font-medium text-deepseek-text";

  const renderPasswordField = () => (
    <>
      <div>
        <label className={labelClass}>{t('auth.password')}</label>
        <input type="password" required value={password} onChange={(e) => setPassword(e.target.value)}
          className={inputClass} placeholder="••••••••" />
        {strength && (
          <div className={`mt-2 ${strength.color}`}>
            <div className="h-1.5 w-full overflow-hidden rounded-full bg-deepseek-border">
              <div className="h-full rounded-full bg-current transition-all duration-300"
                style={{ width: strength.width }} />
            </div>
            <p className="text-xs mt-1">
              {t('auth.strength', { level: t(`auth.strength_${strength.level}`) })}
              {strength.level === 'weak' && ` ${t('auth.passwordRule')}`}
            </p>
          </div>
        )}
      </div>
      <div>
        <label className={labelClass}>{t('auth.confirmPassword')}</label>
        <input type="password" required value={confirmPassword} onChange={(e) => setConfirmPassword(e.target.value)}
          className={inputClass} placeholder={t('auth.confirmPlaceholder')} />
        {confirmPassword && password !== confirmPassword && (
          <p className="text-xs mt-1 text-red-500">{t('auth.passwordMismatch')}</p>
        )}
      </div>
    </>
  );

  const userMode = localStorage.getItem('user_mode');
  const showClawparrotHint = isTauri && userMode === 'clawparrot';

  const handleSkipLogin = () => {
    localStorage.setItem('user_mode', 'selfhosted');
    localStorage.removeItem('ANTHROPIC_API_KEY');
    localStorage.removeItem('ANTHROPIC_BASE_URL');
    localStorage.removeItem('gateway_user');
    localStorage.removeItem('auth_token');
    useSyncStore.getState().resetSync();
    window.location.hash = '#/';
    window.location.reload();
  };

  const openClawparrot = () => {
    // Registration lives on the hosted account service, when one is configured.
    if (!ACCOUNT_SERVICE_URL) return;
    try { import('../utils/tauriAPI').then(m => m.tauriAPI.openExternal(`${ACCOUNT_SERVICE_URL}/register`)); } catch {}
  };

  return (
    <div className="relative flex min-h-screen items-center justify-center bg-deepseek-bg font-sans text-deepseek-text">
      {/* Back button — lets users leave the login page without logging in.
          Uses navigate(-1) if there's history, otherwise navigates to / */}
      <button
        onClick={() => {
          if (window.history.length > 1) navigate(-1);
          else navigate('/');
        }}
        className="absolute top-6 left-6 flex items-center gap-1.5 rounded-md px-3 py-1.5 text-sm text-deepseek-textSecondary transition-colors hover:bg-deepseek-hover hover:text-deepseek-text"
      >
        <ArrowLeft size={16} />
        {t('common.back')}
      </button>
      {showClawparrotHint && (
        <button
          onClick={handleSkipLogin}
          className="absolute top-14 right-6 rounded-md px-3 py-1.5 text-sm text-deepseek-textSecondary transition-colors hover:bg-deepseek-hover hover:text-deepseek-text"
        >
          {t('auth.skip')}
        </button>
      )}
      <div className="surface-card w-full max-w-md p-8">
        <div className="text-center mb-8">
          <h1 className="page-title text-[26px] mb-2">DeepSeek Code</h1>
          <p className="text-deepseek-textSecondary">{t('auth.welcomeBack')}</p>
        </div>

        {showClawparrotHint && view === 'login' && (
          <div className="mb-4 rounded-lg border border-deepseek-border bg-deepseek-hover p-3 text-[13px] leading-relaxed">
            {t('auth.firstUseBefore')}{' '}
            <button onClick={openClawparrot} className="font-medium text-accent-text underline">
              DeepSeek Code
            </button>
            {' '}{t('auth.firstUseAfter')}
          </div>
        )}

        {error && <div className="mb-4 p-3 bg-red-50 text-red-600 text-sm rounded-lg">{error}</div>}
        {message && <div className="mb-4 p-3 bg-green-50 text-green-600 text-sm rounded-lg">{message}</div>}

        {/* Sign in */}
        {view === 'login' && (
          <form onSubmit={handleLogin} className="space-y-4">
            <div>
              <label className={labelClass}>{t('auth.email')}</label>
              <input type="email" required value={email} onChange={(e) => setEmail(e.target.value)}
                className={inputClass} placeholder="name@example.com" />
            </div>
            <div>
              <label className={labelClass}>{t('auth.password')}</label>
              <input type="password" required value={password} onChange={(e) => setPassword(e.target.value)}
                className={inputClass} placeholder="••••••••" />
            </div>
            <button type="submit" disabled={loading} className={btnClass}>
              {loading ? t('auth.signingIn') : t('auth.signIn')}
            </button>
          </form>
        )}

      </div>
    </div>
  );
};

export default Auth;
