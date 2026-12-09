import { notifyUnauthorized } from '../services/bridgeConnection';
import { translate } from '../locales';
import { useUIStore } from '../stores/useUIStore';

// Account login is opt-in; local providers work without a gateway account.
export const loginEnabled = import.meta.env.VITE_ENABLE_LOGIN === 'true';

export function handleUnauthorized() {
  localStorage.removeItem('auth_token');
  localStorage.removeItem('user');
  // A dc-server rejected the access token: show the server login screen.
  notifyUnauthorized();
  if (loginEnabled) {
    window.location.hash = '#/login';
    window.location.reload();
  }
}

/** The error a request throws after the server rejected its sign-in. */
export function authExpiredError(): Error {
  return new Error(translate(useUIStore.getState().language, 'chat.authExpired'));
}
