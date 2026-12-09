import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import PermissionModeSelector from './PermissionModeSelector';
import { useChatStore } from '../stores/useChatStore';
import { getHostPermissionMode, sessionBashPermission, updateHostPermissionMode } from '../api';

vi.mock('../api', () => ({ sessionBashPermission: vi.fn(), getHostPermissionMode: vi.fn(), updateHostPermissionMode: vi.fn() }));

beforeEach(() => {
  vi.resetAllMocks();
  localStorage.clear();
  useChatStore.getState().setPermissionMode('ask_permissions');
  vi.mocked(getHostPermissionMode).mockResolvedValue({ mode: 'ask_permissions', bypass_available: true });
});

it('reads and revokes Bash permission for the selected conversation', async () => {
  vi.mocked(sessionBashPermission).mockResolvedValueOnce({ allowed: true }).mockResolvedValueOnce({ allowed: false });
  render(<PermissionModeSelector conversationId="current-session" />);
  fireEvent.click(screen.getByRole('button', { name: 'Ask permissions' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Revoke session Bash permission' }));
  await waitFor(() => expect(screen.getByText('Session Bash: Not granted')).toBeInTheDocument());
  expect(sessionBashPermission).toHaveBeenCalledWith('current-session', true);
});

it('keeps the current mode when the backend rejects bypass and displays the reason', async () => {
  localStorage.setItem('permission_bypass_confirmed', 'true');
  vi.mocked(updateHostPermissionMode).mockRejectedValue(new Error('Start Desktop with --allow-dangerously-skip-permissions to enable bypass'));
  render(<PermissionModeSelector />);
  fireEvent.click(screen.getByRole('button', { name: 'Ask permissions' }));
  fireEvent.click(screen.getByRole('button', { name: /Bypass permissions/ }));
  expect(await screen.findByRole('alert')).toHaveTextContent('--allow-dangerously-skip-permissions');
  expect(useChatStore.getState().permissionMode).toBe('ask_permissions');
  expect(localStorage.getItem('permission_mode')).toBe('ask_permissions');
});

it('changes the label only after backend confirmation', async () => {
  localStorage.setItem('permission_bypass_confirmed', 'true');
  let resolve!: (value: { mode: string; bypass_available: boolean }) => void;
  vi.mocked(updateHostPermissionMode).mockImplementation(() => new Promise(done => { resolve = done; }));
  render(<PermissionModeSelector />);
  fireEvent.click(screen.getByRole('button', { name: 'Ask permissions' }));
  fireEvent.click(screen.getByRole('button', { name: /Bypass permissions/ }));
  expect(useChatStore.getState().permissionMode).toBe('ask_permissions');
  expect(screen.getByRole('button', { name: /Bypass permissions/ })).toBeDisabled();
  resolve({ mode: 'bypass_permissions', bypass_available: true });
  await waitFor(() => expect(useChatStore.getState().permissionMode).toBe('bypass_permissions'));
  expect(updateHostPermissionMode).toHaveBeenCalledWith('bypass_permissions');
});

it('shows the mode the execution host reports, also outside Desktop', async () => {
  vi.mocked(getHostPermissionMode).mockResolvedValue({ mode: 'plan_mode', bypass_available: false });
  render(<PermissionModeSelector />);
  expect(await screen.findByRole('button', { name: 'Plan mode' })).toBeInTheDocument();
});
