import React, { useEffect, useRef, useState } from 'react';
import { Sun, Moon, Monitor, X } from 'lucide-react';
import { useI18n } from '../hooks/useI18n';
import { openGeneralConfiguration, useGeneralSettingsStore } from '../stores/useGeneralSettingsStore';
import PermissionModeSelector from './PermissionModeSelector';
import LanguagePicker from './LanguagePicker';
import ShellSettings from './ShellSettings';
import Switch from './ui/Switch';
import { SettingsSection, SettingsRow } from './ui/SettingsSection';
import { getErrorMessage } from '../utils/errorHelpers';
import { hasNativeDesktop } from '../services/bridgeConnection';

export default function GeneralPreferences({ chatFont }: { chatFont?: React.ReactNode }) {
  const { t } = useI18n();
  const settings = useGeneralSettingsStore();
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const [openError, setOpenError] = useState('');
  const [opening, setOpening] = useState(false);
  const [fontInput, setFontInput] = useState(String(settings.fontSize));
  const dialogRef = useRef<HTMLDivElement>(null);
  useEffect(() => { setFontInput(String(settings.fontSize)); }, [settings.fontSize]);
  useEffect(() => {
    if (!shortcutsOpen) return;
    const previous = document.activeElement as HTMLElement | null;
    const handleTab = (event: KeyboardEvent) => {
      if (event.key !== 'Tab') return;
      const controls = dialogRef.current?.querySelectorAll<HTMLElement>('button, select');
      if (!controls?.length) return;
      const first = controls[0], last = controls[controls.length - 1];
      if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last.focus(); }
      else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first.focus(); }
    };
    document.addEventListener('keydown', handleTab);
    return () => { document.removeEventListener('keydown', handleTab); previous?.focus(); };
  }, [shortcutsOpen]);
  const control = 'field-control w-auto min-w-[140px]';
  const modeLabel = (mode: string) => mode[0].toUpperCase() + mode.slice(1);
  return (
    <section>
      {(openError || settings.saveError) && <p role="alert" className="mb-4 rounded-lg border border-danger/30 bg-danger-subtle px-3 py-2 text-[13px] text-danger">{openError || settings.saveError}</p>}
      <SettingsSection
        title={t('settingsUi.preferences')}
        actions={hasNativeDesktop() && <button type="button" disabled={opening} className="h-7 rounded-md border border-deepseek-border bg-deepseek-input px-2.5 text-[12px] font-medium text-deepseek-text transition-colors hover:bg-deepseek-hover disabled:opacity-50" onClick={async () => {
          setOpening(true); setOpenError('');
          try { await openGeneralConfiguration(); } catch (error) { setOpenError(getErrorMessage(error)); }
          finally { setOpening(false); }
        }}>{t('general.openConfiguration')}</button>}
      >
        <SettingsRow label={t('general.permission')} description={t('general.permissionDescription')}>
          <PermissionModeSelector value={settings.defaultPermissionMode} onChange={mode => settings.update({ defaultPermissionMode: mode })} className="general-permission-selector" />
        </SettingsRow>
        <SettingsRow label={t('general.language')}><LanguagePicker /></SettingsRow>
        <SettingsRow label={t('general.busySend')} description={t('general.busySendDescription')}>
          <select aria-label={t('general.busySend')} className={control} value={settings.busySendBehavior} onChange={event => settings.update({ busySendBehavior: event.target.value as typeof settings.busySendBehavior })}>
            <option value="queue">Queue</option><option value="steer">Steer</option>
          </select>
        </SettingsRow>
        <SettingsRow label={t('general.chatLinks')} description={t('general.chatLinksDescription')}>
          <select aria-label={t('general.chatLinks')} className={control} value={settings.chatLinks} onChange={event => settings.update({ chatLinks: event.target.value as typeof settings.chatLinks })}>
            <option value="sidebar">{t('general.sidebar')}</option><option value="browser">{t('general.browser')}</option>
          </select>
        </SettingsRow>
        <SettingsRow label={t('general.shortcuts')} description={t('general.shortcutsDescription')}>
          <button type="button" className="h-9 rounded-md border border-deepseek-border bg-deepseek-input px-3 text-[13px] font-medium text-deepseek-text transition-colors hover:bg-deepseek-hover" onClick={() => setShortcutsOpen(true)}>{t('general.editShortcuts')}</button>
        </SettingsRow>
      </SettingsSection>

      <ShellSettings />

      <SettingsSection title={t('settings.appearance')}>
        <SettingsRow label={t('settingsUi.theme')}>
          <div role="group" aria-label={t('settings.appearance')} className="flex rounded-lg bg-[var(--bg-mode-tabs)] p-[3px]">
            {([{ value: 'light', icon: Sun }, { value: 'dark', icon: Moon }, { value: 'system', icon: Monitor }] as const).map(({ value, icon: Icon }) => (
              <button key={value} type="button" aria-pressed={settings.theme === value} onClick={() => settings.update({ theme: value })}
                className={`flex h-7 items-center gap-1.5 rounded-md px-3 text-[13px] transition-colors ${settings.theme === value ? 'bg-[var(--bg-mode-tab-active)] font-medium text-deepseek-text shadow-xs' : 'text-deepseek-textSecondary hover:text-deepseek-text'}`}>
                <Icon size={14} /><span>{t(`general.${value}`)}</span>
              </button>
            ))}
          </div>
        </SettingsRow>
        <SettingsRow label={t('general.fontSize')} description={t('general.fontSizeDescription')}>
          <div className="flex items-center gap-2"><input aria-label={t('general.fontSize')} type="number" min={10} max={32} value={fontInput} onChange={event => {
            setFontInput(event.target.value);
            const size = Number(event.target.value);
            if (size >= 10 && size <= 32) settings.update({ fontSize: size });
          }} onBlur={() => {
            settings.update({ fontSize: fontInput === '' ? settings.fontSize : Number(fontInput) });
            setFontInput(String(useGeneralSettingsStore.getState().fontSize));
          }} className="field-control w-20 text-center tabular-nums" /><span className="text-[13px] text-deepseek-textSecondary">px</span></div>
        </SettingsRow>
        {chatFont}
        <SettingsRow label={t('general.codingView')} description={t('general.codingViewDescription')}>
          <Switch aria-label={t('general.codingView')} checked={settings.showCodingView} onChange={value => settings.update({ showCodingView: value })} />
        </SettingsRow>
        <SettingsRow label={t('general.showAiDisclaimer')} description={t('general.showAiDisclaimerDescription')}>
          <Switch aria-label={t('general.showAiDisclaimer')} checked={settings.showAiDisclaimer} onChange={value => settings.update({ showAiDisclaimer: value })} />
        </SettingsRow>
      </SettingsSection>

      <SettingsSection title={t('settingsUi.conversation')}>
        <fieldset className="min-w-0 px-4 py-3.5">
          <legend className="float-left w-full text-[13px] font-medium text-deepseek-text">{t('general.workDetails')}</legend>
          <p className="clear-both pt-0.5 text-[12px] text-deepseek-textSecondary">{t('general.workDetailsDescription')}</p>
          <div className="mt-3 grid gap-2 sm:grid-cols-2">
            {(['chat', 'work', 'study', 'code'] as const).map(mode => <label key={mode} className="flex items-center justify-between gap-3 rounded-md border border-deepseek-border px-3 py-2">
              <span className="text-[13px]">{modeLabel(mode)}</span>
              <select aria-label={`${modeLabel(mode)} · ${t('general.workDetails')}`} className="field-control h-8 w-auto min-w-[120px]" value={settings.workDetailsByMode[mode]} onChange={event => settings.update({ workDetailsByMode: { ...settings.workDetailsByMode, [mode]: event.target.value as typeof settings.workDetailsByMode[typeof mode] } })}>
                {['compact', 'standard', 'detailed', 'verbose'].map(value => <option key={value} value={value}>{t(`general.${value}`)}</option>)}
              </select>
            </label>)}
          </div>
        </fieldset>
        <fieldset className="min-w-0 px-4 py-3.5">
          <legend className="float-left w-full text-[13px] font-medium text-deepseek-text">{t('general.showUsage')}</legend>
          <p className="clear-both pt-0.5 text-[12px] text-deepseek-textSecondary">{t('general.showUsageDescription')}</p>
          <div className="mt-3 grid gap-2 sm:grid-cols-2">
            {(['chat', 'work', 'study', 'code'] as const).map(mode => <div key={mode} className="flex items-center justify-between gap-3 rounded-md border border-deepseek-border px-3 py-2.5">
              <span className="text-[13px]">{modeLabel(mode)}</span>
              <Switch aria-label={`${modeLabel(mode)} · ${t('general.showUsage')}`} checked={settings.showUsageByMode[mode]} onChange={value => settings.update({ showUsageByMode: { ...settings.showUsageByMode, [mode]: value } })} />
            </div>)}
          </div>
        </fieldset>
      </SettingsSection>
      {shortcutsOpen && <div className="fixed inset-0 z-[110] flex items-center justify-center bg-[var(--bg-overlay)] p-6" onClick={() => setShortcutsOpen(false)} onKeyDown={event => { if (event.key === 'Escape') setShortcutsOpen(false); }}>
        <div ref={dialogRef} role="dialog" aria-modal="true" aria-label={t('general.shortcuts')} className="w-full max-w-md rounded-xl border border-deepseek-border bg-deepseek-input p-5 shadow-elev-xl" onClick={event => event.stopPropagation()}>
          <div className="mb-5 flex items-center justify-between"><h3 className="text-[15px] font-semibold">{t('general.shortcuts')}</h3><button autoFocus aria-label={t('common.close')} onClick={() => setShortcutsOpen(false)} className="rounded-md p-1.5 text-deepseek-textTertiary hover:bg-deepseek-hover hover:text-deepseek-text"><X size={16} /></button></div>
          {(['sendKey', 'newlineKey'] as const).map(key => <label key={key} className="mb-3 flex items-center justify-between gap-4 text-[13px]">
            <span>{t(key === 'sendKey' ? 'settings.sendMessageLabel' : 'settings.newlineLabel')}</span>
            <select className="field-control w-auto min-w-[140px]" value={settings[key]} onChange={event => settings.update({ [key]: event.target.value,
              ...(key === 'sendKey' && event.target.value === settings.newlineKey ? { newlineKey: event.target.value === 'enter' ? 'shift_enter' : 'enter' } : {}),
            })}>
              {(key === 'sendKey' ? ['enter', 'ctrl_enter', 'cmd_enter', 'alt_enter'] : ['enter', 'shift_enter', 'ctrl_enter', 'cmd_enter', 'alt_enter']).filter(value => key !== 'newlineKey' || value !== settings.sendKey).map(value => <option key={value} value={value}>{value.split('_').map(word => word[0].toUpperCase() + word.slice(1)).join('+')}</option>)}
            </select>
          </label>)}
          <p className="mt-4 text-[13px] text-deepseek-textSecondary">{t('general.fixedShortcuts')}</p>
          <p className="mt-1 text-[13px] text-deepseek-textSecondary">{t('rightSidebar.shortcut')}</p>
        </div>
      </div>}
    </section>
  );
}
