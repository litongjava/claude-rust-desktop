import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useUIStore } from '../stores/useUIStore';
import AgentPanel from './AgentPanel';

vi.mock('../api', () => ({
  listWorktrees: vi.fn().mockResolvedValue({ success: true, worktrees: [] }),
  listAgents: vi.fn().mockResolvedValue({ success: true, agents: [] }),
  getIdeStatus: vi.fn().mockResolvedValue({ success: true, status: {
    server_running: true, port: 1234, active_connections: 0, total_connections: 0,
  } }),
  getIdeConnections: vi.fn().mockResolvedValue({ success: true, connections: [] }),
}));
vi.mock('./AgentLauncher', () => ({ default: () => null }));

it('labels the worktree form and explains how to get started on each empty tab', async () => {
  useUIStore.getState().setLanguage('en');
  render(<AgentPanel onClose={vi.fn()} />);
  expect(screen.getByRole('heading', { name: 'Agent worktrees and IDE connections' })).toBeInTheDocument();
  expect(screen.getByText('No worktrees yet. Create one to start a parallel agent.')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'New worktree' }));
  expect(screen.getByPlaceholderText('Branch prefix (optional, default: agent)')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Create worktree' })).toBeDisabled();
  fireEvent.click(screen.getByRole('button', { name: 'Agents' }));
  expect(screen.getByText('No agents yet. Create a worktree with an agent to get started.')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'IDE' }));
  expect(await screen.findByText('No IDE is connected. Install the VS Code extension to connect.')).toBeInTheDocument();
  expect(screen.getByText('127.0.0.1:1234')).toBeInTheDocument();
});
