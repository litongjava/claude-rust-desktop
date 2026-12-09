import type { WorkspaceMode } from '../stores/useWorkspaceModeStore';
import { useI18n } from '../hooks/useI18n';

export type HomeMode = Exclude<WorkspaceMode, 'code'>;

export default function HomeModeSelector({ mode, onChange, disabled = false }: {
  mode: HomeMode;
  onChange: (mode: HomeMode) => void;
  disabled?: boolean;
}) {
  const { t } = useI18n();
  return <div role="group" aria-label={t('chatChrome.modeGroup')} className="flex items-center rounded-lg bg-deepseek-bg p-0.5 text-xs">
    {(['chat', 'work', 'study'] as const).map(value => <button
      key={value}
      type="button"
      aria-pressed={mode === value}
      disabled={disabled}
      onClick={() => onChange(value)}
      className={`rounded-md border px-2.5 py-1 transition-colors disabled:opacity-50 ${mode === value ? 'border-deepseek-border bg-deepseek-input text-deepseek-text shadow-sm' : 'border-transparent text-deepseek-textSecondary hover:text-deepseek-text'}`}
    >{t(`chatChrome.mode${value.charAt(0).toUpperCase()}${value.slice(1)}`)}</button>)}
  </div>;
}
