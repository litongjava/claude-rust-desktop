import React, { useEffect, useState } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import { AlertTriangle, X } from 'lucide-react';
import { getSearchSettings, type SearchSettings } from '../api';
import { useI18n } from '../hooks/useI18n';

export function isSearchConfigured(settings: SearchSettings): boolean {
  return Boolean(
    settings.baseUrl?.trim() &&
      settings.model?.trim() &&
      settings.hasApiKey
  );
}

export default function SearchStartupReminder() {
  const { t } = useI18n();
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
        <span className="font-medium">{t('searchReminder.title')}</span>
        <span className="mx-1.5 text-deepseek-textTertiary">·</span>
        <span className="text-deepseek-textSecondary">{t('searchReminder.line')}</span>
      </div>
      <div className="flex shrink-0 items-center gap-1">
        <button
          type="button"
          onClick={() => navigate('/settings?tab=search')}
          className="btn btn-secondary h-7 px-2.5 text-[12px]"
        >
          {t('searchReminder.configure')}
        </button>
        <button
          type="button"
          aria-label={t('searchReminder.dismiss')}
          onClick={() => setDismissed(true)}
          className="btn-icon"
        >
          <X size={14} />
        </button>
      </div>
    </div>
  );
}
