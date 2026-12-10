import { fireEvent, render, screen, within } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useUIStore } from '../stores/useUIStore';
import { imAPI } from '../utils/tauriAPI';
import IMIntegrationPanel from './IMIntegrationPanel';

vi.mock('../api', () => ({ detectBridgePort: vi.fn().mockResolvedValue(30085) }));
vi.mock('../api/im', () => ({
  startImChannelLogin: vi.fn(), getImChannelLoginStatus: vi.fn(),
  cancelImChannelLogin: vi.fn(), disconnectImChannel: vi.fn(),
}));
vi.mock('../utils/tauriAPI', () => ({
  bridgeAPI: {
    detect: vi.fn().mockResolvedValue([]), getCredentials: vi.fn().mockResolvedValue(null),
  },
  imAPI: {
    listConnections: vi.fn().mockResolvedValue([]),
    getConnectionStatus: vi.fn().mockResolvedValue({ status: 'disconnected' }),
    getMessageStats: vi.fn().mockResolvedValue([]),
    getPermissionMode: vi.fn().mockResolvedValue({ mode: 'open' }),
    getPendingPairingRequests: vi.fn().mockResolvedValue([]),
    getErrorLogs: vi.fn().mockResolvedValue([]),
    connectPlatform: vi.fn(),
  },
}));

it('shows the English setup fields, empty logs and bridge setup instructions', async () => {
  useUIStore.getState().setLanguage('en');
  render(<IMIntegrationPanel onClose={vi.fn()} />);
  expect(screen.getByRole('heading', { name: 'IM integration' })).toBeInTheDocument();

  const telegram = within(screen.getByRole('group', { name: 'Telegram' }));
  fireEvent.click(telegram.getByText('Telegram'));
  expect(telegram.getByLabelText('Bot token')).toHaveAttribute('placeholder', '123456:ABC-DEF...');
  fireEvent.click(telegram.getByRole('button', { name: 'Logs' }));
  expect(telegram.getByText('No errors logged. Check here if a connection or message fails.')).toBeInTheDocument();

  const bridge = within(screen.getByRole('group', { name: 'Lark Bridge' }));
  fireEvent.click(bridge.getByText('Lark Bridge'));
  expect(await bridge.findByText('No Feishu credentials found')).toBeInTheDocument();
  expect(bridge.getByRole('button', { name: 'Start bridge' })).toBeEnabled();
});

it('explains a failed connection, names the platform and preserves the server detail', async () => {
  useUIStore.getState().setLanguage('en');
  vi.mocked(imAPI.connectPlatform).mockRejectedValueOnce('invalid token: $&');
  render(<IMIntegrationPanel onClose={vi.fn()} />);
  const feishu = within(screen.getByRole('group', { name: 'Feishu' }));
  fireEvent.click(feishu.getByText('Feishu'));
  fireEvent.click(feishu.getByRole('button', { name: 'Connect' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(
    'Could not connect to Feishu. Check the credentials and try again. Details: invalid token: $&',
  );
});
