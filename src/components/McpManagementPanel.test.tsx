import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { useUIStore } from '../stores/useUIStore';
import McpManagementPanel from './McpManagementPanel';

vi.mock('../api', () => ({ detectBridgePort: vi.fn().mockResolvedValue(30085) }));
vi.mock('../services/bridgeConnection', () => ({ bridgeOrigin: () => 'http://localhost:30085' }));
afterEach(() => vi.unstubAllGlobals());

it('guides users from the empty server list to the labeled server form', async () => {
  useUIStore.getState().setLanguage('en');
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true, json: async () => ({ servers: [] }) }));
  render(<McpManagementPanel onClose={vi.fn()} />);
  expect(screen.getByRole('heading', { name: 'MCP servers' })).toBeInTheDocument();
  expect(await screen.findByText('Add a server to extend DeepSeek Code with external tools')).toBeInTheDocument();
  expect(screen.getByText('Configured servers: 0')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Add server' }));
  expect(screen.getByRole('heading', { name: 'Add MCP server' })).toBeInTheDocument();
  expect(screen.getByRole('textbox', { name: 'Command' })).toHaveAttribute('placeholder', 'Example: npx -y @modelcontextprotocol/server-filesystem');
});
