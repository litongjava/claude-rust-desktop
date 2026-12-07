import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { ComputerUsePermissionCard } from './ComputerUsePermissionCard';
import { computerUseApi } from '../api/computerUse';

vi.mock('../api/computerUse', () => ({
  computerUseApi: {
    diagnostics: vi.fn(),
    requestPermission: vi.fn(),
  },
}));

describe('ComputerUsePermissionCard', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('guides the user through Accessibility and Screenshots authorization', async () => {
    const onReady = vi.fn();
    vi.mocked(computerUseApi.diagnostics).mockResolvedValue({
      platform: 'macos',
      accessibility_trusted: false,
      screen_recording_granted: false,
      screen_locked: false,
      visible_window_count: 1,
      ready: false,
      hints: [],
    });
    vi.mocked(computerUseApi.requestPermission).mockResolvedValue({
      platform: 'macos',
      kind: 'accessibility',
      opened: true,
      diagnostics: {
        platform: 'macos',
        accessibility_trusted: true,
        screen_recording_granted: true,
        screen_locked: false,
        visible_window_count: 2,
        ready: true,
        hints: [],
      },
    });

    render(<ComputerUsePermissionCard onReady={onReady} pollIntervalMs={0} />);

    await waitFor(() => {
      expect(screen.getByText('Enable DeepSeek Computer Use')).toBeTruthy();
    });

    const allowButtons = screen.getAllByRole('button', { name: 'Allow' });
    expect(allowButtons).toHaveLength(2);

    fireEvent.click(allowButtons[0]);

    await waitFor(() => {
      expect(computerUseApi.requestPermission).toHaveBeenCalledWith('accessibility');
      expect(screen.getAllByText('Done ✓')).toHaveLength(2);
      expect(onReady).toHaveBeenCalledTimes(1);
    });
  });
});
