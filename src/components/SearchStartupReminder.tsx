import React, { useEffect, useState } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import { Globe, X } from 'lucide-react';
import { getSearchSettings, type SearchSettings } from '../api';
import { useI18n } from '../hooks/useI18n';

const DISMISSED = 'search_reminder_dismissed';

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
  // Search is optional: once waved away, the note does not come back.
  const [dismissed, setDismissed] = useState(() => localStorage.getItem(DISMISSED) === 'true');

  // Only where a chat starts: it must not take room from work in progress.
  const hidden = location.pathname !== '/';

  useEffect(() => {
    if (hidden || dismissed) return;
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
  }, [hidden, dismissed, location.pathname]);

  if (hidden || dismissed || !missing) {
    return null;
  }

  return (
    <div
      role="status"
      className="mx-4 mt-3 mb-1 flex shrink-0 items-center gap-3 rounded-lg bg-deepseek-subtle px-3 py-1.5 text-[13px] text-deepseek-text"
    >
      <Globe size={15} className="shrink-0 text-deepseek-textTertiary" />
      <div className="min-w-0 flex-1 truncate">
        <span className="font-medium">{t('searchReminder.title')}</span>
        <span className="ml-2 text-deepseek-textSecondary">{t('searchReminder.line')}</span>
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
          onClick={() => { localStorage.setItem(DISMISSED, 'true'); setDismissed(true); }}
          className="btn-icon"
        >
          <X size={14} />
        </button>
      </div>
    </div>
  );
}
