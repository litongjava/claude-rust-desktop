import React, { useEffect, useState } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import { AlertTriangle, X } from 'lucide-react';
import { getSearchSettings, type SearchSettings } from '../api';

export const WEB_SEARCH_REMINDER_LINE =
  'Web search not configured · run /search-config to set up DeepSeek, OpenAI, or Anthropic';

export function isSearchConfigured(settings: SearchSettings): boolean {
  return Boolean(
    settings.baseUrl?.trim() &&
      settings.model?.trim() &&
      settings.hasApiKey
  );
}

export default function SearchStartupReminder() {
  const location = useLocation();
  const navigate = useNavigate();
  const [missing, setMissing] = useState(false);
  const [dismissed, setDismissed] = useState(false);

  const isSettingsPage = location.pathname === '/settings';

  useEffect(() => {
    if (isSettingsPage || dismissed) return;
    let cancelled = false;
    getSearchSettings()
      .then((settings) => {
        if (!cancelled) {
          setMissing(!isSearchConfigured(settings));
        }
      })
      .catch(() => {
        // Ignore transient startup/bridge errors; never show a false alarm.
      });
    return () => {
      cancelled = true;
    };
  }, [isSettingsPage, dismissed, location.pathname]);

  if (isSettingsPage || dismissed || !missing) {
    return null;
  }

  return (
    <div
      role="status"
      className="mx-4 mt-3 mb-1 flex shrink-0 items-center gap-3 rounded-lg border border-warning/30 bg-warning-subtle px-3 py-2 text-[13px] text-deepseek-text"
    >
      <AlertTriangle size={15} className="shrink-0 text-warning" />
      <div className="min-w-0 flex-1 truncate">
        <span className="font-medium">System Reminder</span>
        <span className="mx-1.5 text-deepseek-textTertiary">·</span>
        <span className="text-deepseek-textSecondary">{WEB_SEARCH_REMINDER_LINE}</span>
      </div>
      <div className="flex shrink-0 items-center gap-1">
        <button
          type="button"
          onClick={() => navigate('/settings?tab=search')}
          className="h-7 rounded-md border border-deepseek-border bg-deepseek-input px-2.5 text-[12px] font-medium text-deepseek-text transition-colors hover:bg-deepseek-hover"
        >
          Configure
        </button>
        <button
          type="button"
          aria-label="Dismiss reminder"
          onClick={() => setDismissed(true)}
          className="rounded-md p-1.5 text-deepseek-textTertiary transition-colors hover:bg-deepseek-hover hover:text-deepseek-text"
        >
          <X size={14} />
        </button>
      </div>
    </div>
  );
}
