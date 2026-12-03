import { beforeEach, describe, expect, it, vi } from 'vitest';

const openMock = vi.fn();
const hasNativeDesktopMock = vi.fn();

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: (...args: unknown[]) => openMock(...args),
}));

vi.mock('../../services/bridgeConnection', () => ({
  hasNativeDesktop: () => hasNativeDesktopMock(),
}));

import {
  isNativeDesktopFileDialogAvailable,
  pickNativeDesktopFiles,
} from './nativeFileDialog';

describe('nativeFileDialog', () => {
  beforeEach(() => {
    openMock.mockReset();
    hasNativeDesktopMock.mockReset();
  });

  it('returns null without invoking Tauri dialog outside Desktop mode', async () => {
    hasNativeDesktopMock.mockReturnValue(false);
    expect(isNativeDesktopFileDialogAvailable()).toBe(false);
    expect(await pickNativeDesktopFiles()).toBeNull();
    expect(openMock).not.toHaveBeenCalled();
  });

  it('normalizes single and multiple paths returned by Tauri dialog.open', async () => {
    hasNativeDesktopMock.mockReturnValue(true);
    expect(isNativeDesktopFileDialogAvailable()).toBe(true);

    openMock.mockResolvedValueOnce('D:/docs/report.pdf');
    expect(await pickNativeDesktopFiles()).toEqual(['D:/docs/report.pdf']);

    openMock.mockResolvedValueOnce(['D:/docs/a.pdf', 'D:/docs/b.png']);
    expect(await pickNativeDesktopFiles()).toEqual(['D:/docs/a.pdf', 'D:/docs/b.png']);

    openMock.mockResolvedValueOnce(null);
    expect(await pickNativeDesktopFiles()).toBeNull();
  });
});
