import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import DreamControls from './DreamControls';
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
const snapshot = { config: { enabled: true, provider: 'saved', model: 'm', min_hours: 24, min_memories: 5 }, memory: { pending: 3, last_run: null, runs: 0 }, services: [] };
beforeEach(() => { vi.resetAllMocks(); vi.mocked(invoke).mockResolvedValue(snapshot); });
it('requires saving edited model configuration before starting and exposes backend failures', async () => {
  render(<DreamControls onComplete={vi.fn()} />);
  await waitFor(() => expect(screen.getByLabelText('Consolidation model')).toHaveValue('m'));
  fireEvent.change(screen.getByLabelText('Consolidation model'), { target: { value: 'other' } });
  expect(screen.getByText('Consolidate now')).toBeDisabled();
  fireEvent.click(screen.getByText('Save consolidation settings'));
  await waitFor(() => expect(screen.getByText('Consolidate now')).not.toBeDisabled());
  expect(invoke).toHaveBeenCalledWith('peripheral_command', { request: { action: 'dream_config', config: { ...snapshot.config, model: 'other' } } });
  vi.mocked(invoke).mockRejectedValueOnce('Provider unavailable');
  fireEvent.click(screen.getByText('Consolidate now'));
  expect(await screen.findByRole('alert')).toHaveTextContent('Provider unavailable');
});
it('stops the actual shared automatic host', async () => {
  vi.mocked(invoke).mockResolvedValue({ ...snapshot, services: [{ name: 'auto-dream', state: 'running', error: null }] });
  render(<DreamControls onComplete={vi.fn()} />);
  await waitFor(() => expect(screen.getByText('Stop auto-consolidation')).not.toBeDisabled());
  fireEvent.click(screen.getByText('Stop auto-consolidation'));
  await waitFor(() => expect(invoke).toHaveBeenCalledWith('peripheral_command', { request: { action: 'dream_stop', automatic: true } }));
});
