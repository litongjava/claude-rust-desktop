import React, { useCallback, useEffect, useState } from 'react';
import {
  computerUseApi,
  type ComputerUseDiagnostics,
  type ComputerUsePermissionKind,
} from '../api/computerUse';

export interface ComputerUsePermissionCardProps {
  /** Optional callback invoked once all required permissions are granted. */
  onReady?: (diagnostics: ComputerUseDiagnostics) => void;
  /** Polling interval in milliseconds while waiting for OS permissions (0 disables polling). */
  pollIntervalMs?: number;
}

/**
 * Two-step macOS Computer Use permission onboarding card (Accessibility -> Screenshots),
 * modeled after native two-card OS authorization flows with live status polling.
 */
export const ComputerUsePermissionCard: React.FC<ComputerUsePermissionCardProps> = ({
  onReady,
  pollIntervalMs = 2000,
}) => {
  const [diag, setDiag] = useState<ComputerUseDiagnostics | null>(null);
  const [loading, setLoading] = useState(true);
  const [busyKind, setBusyKind] = useState<ComputerUsePermissionKind | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      const next = await computerUseApi.diagnostics();
      setDiag(next);
      setError(null);
      if (next.ready && onReady) {
        onReady(next);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [onReady]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    if (pollIntervalMs <= 0 || !diag || diag.ready) {
      return;
    }
    const timer = window.setInterval(() => {
      void refresh();
    }, pollIntervalMs);
    return () => window.clearInterval(timer);
  }, [diag, pollIntervalMs, refresh]);

  const handleAllow = async (kind: ComputerUsePermissionKind) => {
    setBusyKind(kind);
    try {
      const res = await computerUseApi.requestPermission(kind);
      setDiag(res.diagnostics);
      setError(null);
      if (res.diagnostics.ready && onReady) {
        onReady(res.diagnostics);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKind(null);
    }
  };

  if (loading && !diag) {
    return (
      <div className="rounded-xl border border-zinc-200 dark:border-zinc-700 p-4 text-sm text-zinc-500">
        Checking Computer Use permissions...
      </div>
    );
  }

  if (diag && diag.platform !== 'macos') {
    return (
      <div className="rounded-xl border border-zinc-200 dark:border-zinc-700 p-4 text-sm">
        <div className="font-medium">Computer Use ({diag.platform})</div>
        <div className="mt-1 text-zinc-500">
          {diag.ready ? 'Ready to use.' : diag.hints.join(' ')}
        </div>
      </div>
    );
  }

  const axGranted = Boolean(diag?.accessibility_trusted);
  const srGranted = Boolean(diag?.screen_recording_granted);
  const locked = Boolean(diag?.screen_locked);

  return (
    <div className="rounded-2xl border border-zinc-200 dark:border-zinc-700 bg-zinc-50/70 dark:bg-zinc-900/60 p-5 space-y-4">
      <div className="text-center space-y-1">
        <h3 className="text-base font-semibold text-zinc-900 dark:text-zinc-100">
          Enable DeepSeek Computer Use
        </h3>
        <p className="text-xs text-zinc-500 dark:text-zinc-400">
          Grant macOS Accessibility and Screen Recording permissions so DeepSeek Code can observe
          and interact with desktop apps.
        </p>
      </div>

      {error && (
        <div className="rounded-lg bg-red-50 dark:bg-red-950/40 px-3 py-2 text-xs text-red-600 dark:text-red-300">
          {error}
        </div>
      )}

      {locked && (
        <div className="rounded-lg bg-amber-50 dark:bg-amber-950/40 px-3 py-2 text-xs text-amber-700 dark:text-amber-300">
          macOS desktop session is currently locked. Unlock the screen before taking screenshots.
        </div>
      )}

      <div className="space-y-2.5">
        <div className="flex items-center justify-between gap-3 rounded-xl border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800/80 px-4 py-3">
          <div>
            <div className="text-sm font-medium text-zinc-900 dark:text-zinc-100">
              Accessibility
            </div>
            <div className="text-xs text-zinc-500 dark:text-zinc-400">
              Allows DeepSeek Code to inspect app UI trees and click controls
            </div>
          </div>
          {axGranted ? (
            <span className="text-xs font-medium text-emerald-600 dark:text-emerald-400">
              Done ✓
            </span>
          ) : (
            <button
              type="button"
              disabled={busyKind !== null}
              onClick={() => void handleAllow('accessibility')}
              className="rounded-full bg-blue-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              {busyKind === 'accessibility' ? 'Opening...' : 'Allow'}
            </button>
          )}
        </div>

        <div className="flex items-center justify-between gap-3 rounded-xl border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800/80 px-4 py-3">
          <div>
            <div className="text-sm font-medium text-zinc-900 dark:text-zinc-100">
              Screenshots
            </div>
            <div className="text-xs text-zinc-500 dark:text-zinc-400">
              Allows DeepSeek Code to capture window screenshots to verify state
            </div>
          </div>
          {srGranted ? (
            <span className="text-xs font-medium text-emerald-600 dark:text-emerald-400">
              Done ✓
            </span>
          ) : (
            <button
              type="button"
              disabled={busyKind !== null}
              onClick={() => void handleAllow('screen_recording')}
              className={`rounded-full px-3.5 py-1.5 text-xs font-medium disabled:opacity-50 ${
                axGranted
                  ? 'bg-blue-600 text-white hover:bg-blue-700'
                  : 'bg-zinc-200 dark:bg-zinc-700 text-zinc-700 dark:text-zinc-200 hover:bg-zinc-300'
              }`}
            >
              {busyKind === 'screen_recording' ? 'Opening...' : 'Allow'}
            </button>
          )}
        </div>
      </div>

      {diag?.ready && (
        <div className="text-center text-xs font-medium text-emerald-600 dark:text-emerald-400">
          Computer Use is ready on macOS.
        </div>
      )}
    </div>
  );
};
