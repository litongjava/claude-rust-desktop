import { beforeEach, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import McpLegacyImport from './McpLegacyImport';

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
// The page talks to mcpApi; this maps each call to a named command so the
// assertions read as the operations the page performs.
vi.mock('../api/mcp', () => ({ mcpApi: {
  listServers: () => invoke('mcp_list_servers'),
  listTools: () => invoke('mcp_list_tools'),
  getStates: () => invoke('mcp_get_states'),
  addServer: (config: unknown) => invoke('mcp_add_server', { config }),
  updateServer: (id: string, config: unknown) => invoke('mcp_update_server', { id, config }),
  removeServer: (id: string) => invoke('mcp_remove_server', { id }),
  startServer: (id: string) => invoke('mcp_start_server', { id }),
  stopServer: (id: string) => invoke('mcp_stop_server', { id }),
  restartServer: (id: string) => invoke('mcp_restart_server', { id }),
  setState: (id: string, state: string) => invoke('mcp_set_state', { id, state }),
  importLegacy: (source: string, preview: boolean) => invoke('mcp_import_legacy', { source, preview }),
} }));

beforeEach(() => vi.resetAllMocks());
it('requires a preview and invalidates it when the source changes', async () => {
  vi.mocked(invoke).mockResolvedValue({ imported: ['fixture'], skipped: [], preview: true, backup: null });
  const refresh = vi.fn().mockResolvedValue(undefined);
  render(<McpLegacyImport onImported={refresh} />);
  const input = screen.getByLabelText('Legacy MCP settings path');
  const confirm = screen.getByText('Import');
  expect(confirm).toBeDisabled();
  fireEvent.change(input, { target: { value: 'D:/old/settings.json' } });
  fireEvent.click(screen.getByText('Preview import'));
  await waitFor(() => expect(confirm).toBeEnabled());
  expect(invoke).toHaveBeenCalledWith('mcp_import_legacy', { source: 'D:/old/settings.json', preview: true });
  fireEvent.change(input, { target: { value: 'D:/other/settings.json' } });
  expect(confirm).toBeDisabled();
  fireEvent.click(screen.getByText('Preview import'));
  await waitFor(() => expect(confirm).toBeEnabled());
  vi.mocked(invoke).mockResolvedValue({ imported: ['fixture'], skipped: [], preview: false, backup: 'D:/backup.json' });
  fireEvent.click(confirm);
  await screen.findByText('Backup: D:/backup.json');
  expect(refresh).toHaveBeenCalledOnce();
});

it('shows conflicts and requires another preview after failure', async () => {
  vi.mocked(invoke).mockRejectedValue(new Error('MCP server fixture conflicts'));
  render(<McpLegacyImport onImported={vi.fn()} />);
  fireEvent.change(screen.getByLabelText('Legacy MCP settings path'), { target: { value: 'D:/old.json' } });
  fireEvent.click(screen.getByText('Preview import'));
  expect(await screen.findByRole('alert')).toHaveTextContent('conflicts');
  expect(screen.getByText('Import')).toBeDisabled();
});
