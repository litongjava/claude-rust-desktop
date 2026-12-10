import { API_BASE, rememberServerToken, waitForApiReady, type ServerUser } from '../../services/bridgeConnection';

/** A refused account request; `code` is the server's stable error code. */
export class AccountError extends Error {
  constructor(public readonly code: string) {
    super(code);
    this.name = 'AccountError';
  }
}

async function call<T>(path: string, init: RequestInit = {}): Promise<T> {
  await waitForApiReady();
  const token = localStorage.getItem('bridge_api_key');
  let response: Response;
  try {
    response = await fetch(`${API_BASE}${path}`, {
      ...init,
      headers: {
        'Content-Type': 'application/json',
        ...(token ? { Authorization: `Bearer ${token}` } : {}),
      },
    });
  } catch {
    throw new AccountError('unreachable');
  }
  const body = await response.json().catch(() => ({}));
  if (!response.ok) throw new AccountError(body.code || 'failed');
  return body as T;
}

export async function changeOwnPassword(current: string, next: string): Promise<void> {
  const { token } = await call<{ token: string }>('/auth/password', {
    method: 'POST',
    body: JSON.stringify({ current, new: next }),
  });
  // Changing the password ended every login, this one included.
  rememberServerToken(token);
}

export const listAccounts = () => call<{ users: ServerUser[] }>('/admin/users').then(body => body.users);

export const createAccount = (username: string, password: string, admin: boolean) =>
  call<{ user: ServerUser }>('/admin/users', {
    method: 'POST',
    body: JSON.stringify({ username, password, admin }),
  }).then(body => body.user);

export const updateAccount = (id: string, change: { disabled?: boolean; admin?: boolean; password?: string }) =>
  call<{ user: ServerUser }>(`/admin/users/${encodeURIComponent(id)}`, {
    method: 'PATCH',
    body: JSON.stringify(change),
  }).then(body => body.user);

export const registrationOpen = () =>
  call<{ registration_open: boolean }>('/admin/settings').then(body => body.registration_open);

export const setRegistrationOpen = (open: boolean) =>
  call<{ registration_open: boolean }>('/admin/settings', {
    method: 'PUT',
    body: JSON.stringify({ registration_open: open }),
  }).then(body => body.registration_open);
