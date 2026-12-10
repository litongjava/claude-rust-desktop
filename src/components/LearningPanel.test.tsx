import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import LearningPanel from './LearningPanel';
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

it('shows opt-in state and sends feedback without executing suggested tools', async () => {
  vi.mocked(invoke).mockImplementation(async (_cmd, args) => {
    const request = (args as { request: { action: string } }).request;
    if (request.action === 'learning_status') return { enabled: false, experiences: [{ id: 'e1', tools_used: ['Read'], success: false, feedback: null }], suggestions: [] };
    if (request.action === 'performance_status') return { enabled: false, provider_id: '', model_id: '' };
    return {};
  });
  render(<LearningPanel />);
  await screen.findByText(/1 runs recorded/);
  fireEvent.click(screen.getByText('Turn on learning'));
  await waitFor(() => expect(invoke).toHaveBeenCalledWith('peripheral_command', { request: { action: 'learning_configure', enabled: true } }));
  await screen.findByRole('status');
  fireEvent.click(screen.getByText('Not helpful'));
  await waitFor(() => expect(invoke).toHaveBeenCalledWith('peripheral_command', { request: { action: 'learning_feedback', id: 'e1', rating: 0 } }));
  expect(vi.mocked(invoke).mock.calls.every(([name]) => name === 'peripheral_command')).toBe(true);
});
