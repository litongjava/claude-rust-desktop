import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';

const json = (body: unknown, ok = true, status = 200) => ({ ok, status, json: async () => body });

beforeEach(() => {
  vi.resetModules();
  vi.stubEnv('DEV', false);
  localStorage.clear();
  localStorage.setItem('app_language', 'en');
});
afterEach(() => { vi.unstubAllEnvs(); vi.unstubAllGlobals(); });

it('shows the token login for a dc-server, then the app after a successful sign-in', async () => {
  let authenticated = false;
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    if (url.endsWith('/health')) return json({ status: 'healthy', database: true });
    if (url.endsWith('/api/auth/login')) {
      authenticated = JSON.parse(String(init?.body)).token === 'right';
      return authenticated ? json({ ok: true }) : json({}, false, 401);
    }
    return json({ authenticated, server_mode: true });
  }));
  const { default: ServerGate } = await import('./ServerGate');
  render(<ServerGate><p>App content</p></ServerGate>);
  const token = await screen.findByLabelText('Access token');
  expect(screen.queryByLabelText('Server address')).not.toBeInTheDocument();

  fireEvent.change(token, { target: { value: 'wrong' } });
  fireEvent.click(screen.getByRole('button', { name: 'Sign in' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('The access token is incorrect.');

  fireEvent.change(token, { target: { value: 'right' } });
  fireEvent.click(screen.getByRole('button', { name: 'Sign in' }));
  expect(await screen.findByText('App content')).toBeInTheDocument();
});

it('lets the user enter another server address', async () => {
  vi.stubGlobal('fetch', vi.fn(async (url: string) => url.endsWith('/health')
    ? json({ status: 'healthy', database: true })
    : json({ authenticated: false, server_mode: true })));
  const { default: ServerGate } = await import('./ServerGate');
  render(<ServerGate><p>App content</p></ServerGate>);
  fireEvent.click(await screen.findByRole('button', { name: 'Use another server' }));
  expect(screen.getByLabelText('Server address')).toBeInTheDocument();
});

it('passes straight through on the development proxy', async () => {
  vi.stubEnv('DEV', true);
  const { default: ServerGate } = await import('./ServerGate');
  render(<ServerGate><p>App content</p></ServerGate>);
  await waitFor(() => expect(screen.getByText('App content')).toBeInTheDocument());
});

it('names an unreachable server without showing internal codes', async () => {
  vi.stubGlobal('fetch', vi.fn(async (url: string) => {
    if (url.startsWith('https://down.example')) throw new TypeError('Failed to fetch');
    return url.endsWith('/health') ? json({ status: 'healthy', database: true }) : json({ authenticated: false, server_mode: true });
  }));
  const { default: ServerGate } = await import('./ServerGate');
  render(<ServerGate><p>App content</p></ServerGate>);
  fireEvent.click(await screen.findByRole('button', { name: 'Use another server' }));
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: 'https://down.example' } });
  fireEvent.change(screen.getByLabelText('Access token'), { target: { value: 'token' } });
  fireEvent.click(screen.getByRole('button', { name: 'Sign in' }));
  const alert = await screen.findByRole('alert');
  expect(alert).toHaveTextContent('Cannot reach the server. https://down.example');
  expect(alert.textContent).not.toMatch(/unreachable|needsServer/);
});

/** A dc-server with accounts: `alice` / `correct horse` signs in. */
function accountServer(options: { hasUsers?: boolean; registrationOpen?: boolean; keyLogin?: boolean } = {}) {
  let signedIn = false;
  const calls: { url: string; body?: Record<string, string> }[] = [];
  const fetch = vi.fn(async (url: string, init?: RequestInit) => {
    const body = init?.body ? JSON.parse(String(init.body)) : undefined;
    calls.push({ url, body });
    if (url.endsWith('/health')) return json({ status: 'healthy', database: true });
    if (url.endsWith('/api/auth/login') || url.endsWith('/api/auth/register')) {
      if (url.endsWith('/register') || (body.username === 'alice' && body.password === 'correct horse')) {
        signedIn = true;
        return json({ token: 'dcu_session', user: { username: body.username } });
      }
      return json({ code: 'invalid_credentials' }, false, 401);
    }
    return json({
      authenticated: signedIn,
      server_mode: true,
      accounts: true,
      has_users: options.hasUsers ?? true,
      registration_open: options.registrationOpen ?? true,
      key_login: options.keyLogin ?? true,
    });
  });
  vi.stubGlobal('fetch', fetch);
  return calls;
}

it('signs in with a username and password and keeps the account session', async () => {
  accountServer();
  const { default: ServerGate } = await import('./ServerGate');
  render(<ServerGate><p>App content</p></ServerGate>);
  expect(await screen.findByRole('heading', { name: 'Sign in to DeepSeek Code' })).toBeInTheDocument();
  await waitFor(() => expect(screen.getByRole('button', { name: 'Sign in' })).toBeInTheDocument());

  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'alice' } });
  fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'wrong horse' } });
  fireEvent.click(screen.getByRole('button', { name: 'Sign in' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('The username or password is incorrect.');

  fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'correct horse' } });
  fireEvent.click(screen.getByRole('button', { name: 'Sign in' }));
  expect(await screen.findByText('App content')).toBeInTheDocument();
  expect(localStorage.getItem('bridge_api_key')).toBe('dcu_session');
});

it('creates the administrator account on a server without accounts yet', async () => {
  const calls = accountServer({ hasUsers: false });
  const { default: ServerGate } = await import('./ServerGate');
  render(<ServerGate><p>App content</p></ServerGate>);
  expect(await screen.findByRole('heading', { name: 'Create the administrator account' })).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Already have an account? Sign in' })).not.toBeInTheDocument();
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'alice' } });
  fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'correct horse' } });
  fireEvent.click(screen.getByRole('button', { name: 'Create administrator' }));
  expect(await screen.findByText('App content')).toBeInTheDocument();
  expect(calls.some(call => call.url.endsWith('/api/auth/register') && call.body?.username === 'alice')).toBe(true);
});

it('switches between signing in, creating an account and the access token', async () => {
  accountServer();
  const { default: ServerGate } = await import('./ServerGate');
  render(<ServerGate><p>App content</p></ServerGate>);
  fireEvent.click(await screen.findByRole('button', { name: 'No account yet? Create one' }));
  expect(screen.getByRole('heading', { name: 'Create an account' })).toBeInTheDocument();
  expect(screen.getByText('At least 8 characters.')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Sign in with the access token' }));
  expect(screen.getByLabelText('Access token')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Sign in with an account' }));
  expect(screen.getByLabelText('Username')).toBeInTheDocument();
});

it('hides sign-up and the access token when the server turns them off', async () => {
  accountServer({ registrationOpen: false, keyLogin: false });
  const { default: ServerGate } = await import('./ServerGate');
  render(<ServerGate><p>App content</p></ServerGate>);
  expect(await screen.findByRole('heading', { name: 'Sign in to DeepSeek Code' })).toBeInTheDocument();
  await waitFor(() => expect(screen.getByLabelText('Username')).toBeInTheDocument());
  expect(screen.queryByRole('button', { name: 'No account yet? Create one' })).not.toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Sign in with the access token' })).not.toBeInTheDocument();
});
