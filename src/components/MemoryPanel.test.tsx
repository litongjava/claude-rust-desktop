import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryPanel } from './MemoryPanel';
import { memoryApi } from '../api/memory';

vi.mock('../api/memory', () => ({ memoryApi: { stats: vi.fn(), config: vi.fn(), search: vi.fn(), update: vi.fn(), remove: vi.fn(), ingest: vi.fn(), saveConfig: vi.fn(), clear: vi.fn(), exportArchive: vi.fn(), importArchive: vi.fn() } }));

const config = { enabled: true, search_top_k: 5, compression_threshold_tokens: 2500000, min_importance_threshold: 0.3 };

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(memoryApi.stats).mockResolvedValue({ total_memories: 1, total_tokens_approx: 12, backend: 'Local SQLite' });
  vi.mocked(memoryApi.config).mockResolvedValue(config);
  vi.mocked(memoryApi.search).mockResolvedValue([{ id: 'one', content: 'Use PostgreSQL', importance: 0.7, created_at: '2026-10-14T00:00:00Z' }]);
});

describe('long-term memory management', () => {
  it('edits and deletes a single memory', async () => {
    vi.mocked(memoryApi.update).mockResolvedValue({});
    vi.mocked(memoryApi.remove).mockResolvedValue({});
    vi.spyOn(window, 'confirm').mockReturnValue(true);
    render(<MemoryPanel />);
    await screen.findByText('Use PostgreSQL');
    fireEvent.click(screen.getByLabelText('Edit this memory'));
    fireEvent.change(screen.getByLabelText('Edit memory content'), { target: { value: 'Use SQLite' } });
    fireEvent.click(screen.getByText('Save changes'));
    await waitFor(() => expect(memoryApi.update).toHaveBeenCalledWith('one', 'Use SQLite', 0.7));
    await screen.findByText('Memory updated.');
    fireEvent.click(screen.getByLabelText('Delete this memory'));
    await waitFor(() => expect(memoryApi.remove).toHaveBeenCalledWith('one'));
    expect(window.confirm).toHaveBeenCalled();
  });

  it('keeps a memory when deletion is not confirmed', async () => {
    vi.spyOn(window, 'confirm').mockReturnValue(false);
    render(<MemoryPanel />);
    await screen.findByText('Use PostgreSQL');
    fireEvent.click(screen.getByLabelText('Delete this memory'));
    expect(memoryApi.remove).not.toHaveBeenCalled();
  });

  it('requires a successful preview and invalidates it when the input changes', async () => {
    vi.mocked(memoryApi.importArchive).mockResolvedValue({ imported: 1, skipped: 0, preview: true, backup: null });
    render(<MemoryPanel />);
    await screen.findByText('Use PostgreSQL');
    expect(screen.getByText('Import')).toBeDisabled();
    fireEvent.change(screen.getByLabelText('Memory import JSON'), { target: { value: '[]' } });
    fireEvent.click(screen.getByText('Preview import'));
    await waitFor(() => expect(screen.getByText('Import')).not.toBeDisabled());
    expect(memoryApi.importArchive).toHaveBeenCalledWith([], true);
    fireEvent.change(screen.getByLabelText('Memory import JSON'), { target: { value: '[{}]' } });
    expect(screen.getByText('Import')).toBeDisabled();
    vi.mocked(memoryApi.importArchive).mockRejectedValue(new Error('Memory ID conflict'));
    fireEvent.click(screen.getByText('Preview import'));
    expect(await screen.findByRole('alert')).toHaveTextContent('Memory ID conflict');
    expect(screen.getByText('Import')).toBeDisabled();
  });
  it('loads saved memories and adds a manual memory', async () => {
    render(<MemoryPanel />);
    await screen.findByText('Use PostgreSQL');
    fireEvent.click(screen.getByText('Add memory'));
    fireEvent.change(screen.getByLabelText('Memory content'), { target: { value: 'Prefer Chinese replies' } });
    fireEvent.click(screen.getByText('Save memory'));
    await waitFor(() => expect(memoryApi.ingest).toHaveBeenCalledWith('Prefer Chinese replies', 0.7));
    expect(await screen.findByRole('status')).toHaveTextContent('Memory saved');
  });

  it('keeps existing memories visible and reports a failed clear', async () => {
    vi.spyOn(window, 'confirm').mockReturnValue(true);
    vi.mocked(memoryApi.clear).mockRejectedValue(new Error('Storage is unavailable'));
    render(<MemoryPanel />);
    await screen.findByText('Use PostgreSQL');
    fireEvent.click(screen.getByLabelText('Clear memory'));
    expect(await screen.findByRole('alert')).toHaveTextContent('Storage is unavailable');
    expect(screen.getByText('Use PostgreSQL')).toBeInTheDocument();
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });

  it('saves disabled memory settings instead of only changing UI state', async () => {
    render(<MemoryPanel />);
    await screen.findByText('Use PostgreSQL');
    fireEvent.click(screen.getByLabelText('Memory settings'));
    fireEvent.click(screen.getByLabelText('Turn on long-term memory'));
    fireEvent.click(screen.getByText('Save settings'));
    await waitFor(() => expect(memoryApi.saveConfig).toHaveBeenCalledWith({ ...config, enabled: false }));
  });
});
