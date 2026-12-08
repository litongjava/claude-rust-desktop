import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ChevronDown, Folder, Search, Wrench, Puzzle, SquarePen, Terminal, Cpu, Eye, Code, Palette, Sparkles, Brain, Users, Smartphone, Globe, Network, Github, BookOpen, Monitor, LayoutGrid } from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { useI18n } from '../hooks/useI18n';
import { useGeneralSettingsStore } from '../stores/useGeneralSettingsStore';

const isMacPlatform = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent);
export const SEARCH_SHORTCUT_LABEL = isMacPlatform ? '⌘K' : 'Ctrl K';

export default function SidebarNavigation({ collapsed, onNewChat, onSearch, onPanel, onNavigate, onSwarm }: {
  collapsed: boolean; onNewChat: () => void; onSearch: () => void;
  onPanel: (panel: string) => void; onNavigate: (label: string) => void; onSwarm: () => void;
}) {
  const navigate = useNavigate();
  const { t } = useI18n();
  const showCodingView = useGeneralSettingsStore(state => state.showCodingView);
  const [expanded, setExpanded] = useState<string | null>(null);
  const [position, setPosition] = useState({ left: 48, top: 96 });
  const menuRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const [toolbar, setToolbar] = useState<HTMLElement | null>(null);
  useEffect(() => { setToolbar(document.getElementById('desktop-tool-menus')); }, []);
  useEffect(() => {
    if (!expanded) return;
    const outside = (event: MouseEvent) => {
      if (!menuRef.current?.contains(event.target as Node) && !triggerRef.current?.contains(event.target as Node)) setExpanded(null);
    };
    const focusOutside = (event: FocusEvent) => {
      if (!menuRef.current?.contains(event.target as Node) && !triggerRef.current?.contains(event.target as Node)) setExpanded(null);
    };
    menuRef.current?.querySelector<HTMLButtonElement>('button')?.focus();
    const key = (event: KeyboardEvent) => {
      if (event.key === 'Escape') { setExpanded(null); triggerRef.current?.focus(); }
    };
    const resize = () => setExpanded(null);
    document.addEventListener('mousedown', outside);
    document.addEventListener('focusin', focusOutside);
    window.addEventListener('keydown', key);
    window.addEventListener('resize', resize);
    return () => { document.removeEventListener('mousedown', outside); document.removeEventListener('focusin', focusOutside); window.removeEventListener('keydown', key); window.removeEventListener('resize', resize); };
  }, [expanded]);
  const tools = [
    { label: t('sidebar.terminal'), icon: Terminal, action: () => onPanel('terminal') },
    ...(showCodingView ? [{ label: t('sidebar.agent'), icon: Cpu, action: () => onPanel('agent') }] : []),
    { label: t('sidebar.preview'), icon: Eye, action: () => onPanel('preview') },
    { label: t('sidebar.code'), icon: Code, action: () => onNavigate('Code') },
    { label: t('sidebar.design'), icon: Palette, action: () => onNavigate('Design') },
    { label: t('sidebar.artifacts'), icon: Sparkles, action: () => onNavigate('Artifacts') },
    { label: t('sidebar.memory'), icon: Brain, action: () => onNavigate('Memory') },
    { label: t('sidebar.knowledge'), icon: BookOpen, action: () => onPanel('knowledge') },
    { label: t('sidebar.appStudio'), icon: LayoutGrid, action: () => onPanel('appstudio') },
    { label: t('sidebar.swarmCollaboration'), icon: Users, action: onSwarm },
    { label: t('sidebar.computerUse'), icon: Monitor, action: () => onPanel('computerUse') },
    { label: t('sidebar.browser'), icon: Globe, action: () => onPanel('browser') },
  ];
  const extensions = [
    { label: t('sidebar.customize'), icon: Puzzle, action: () => navigate('/customize') },
    { label: t('sidebar.imIntegration'), icon: Network, action: () => onPanel('im') },
    { label: t('sidebar.h5Access'), icon: Smartphone, action: () => onPanel('h5') },
    { label: 'GitHub', icon: Github, action: () => onPanel('github') },
  ];
  const rowClass = `flex h-8 w-full items-center gap-2.5 rounded-md text-left text-[13px] text-deepseek-navActive transition-colors hover:bg-deepseek-hover hover:text-deepseek-text ${collapsed ? 'justify-center px-0' : 'px-2'}`;
  const menuItemClass = 'flex h-8 w-full items-center gap-2.5 rounded-md px-2 text-left text-[13px] text-deepseek-text transition-colors hover:bg-deepseek-hover focus-visible:bg-deepseek-hover focus-visible:outline-none';
  const groups = <div className="flex items-center gap-0.5" aria-label="Tools and extensions">
    {[{ id: 'tools', label: t('sidebar.tools'), icon: Wrench, items: tools }, { id: 'extensions', label: t('sidebar.extensions'), icon: Puzzle, items: extensions }].map(group => <div key={group.id}>
      <button type="button" aria-label={group.label} aria-haspopup="menu" aria-expanded={expanded === group.id} onClick={event => { triggerRef.current = event.currentTarget; const rect = event.currentTarget.getBoundingClientRect(); setPosition({ left: Math.max(8, Math.min(rect.left, window.innerWidth - 240)), top: rect.bottom + 6 }); setExpanded(expanded === group.id ? null : group.id); }} className={`flex h-7 items-center gap-1.5 rounded-md px-2 text-[13px] transition-colors hover:bg-deepseek-hover hover:text-deepseek-text ${expanded === group.id ? 'bg-deepseek-hover text-deepseek-text' : 'text-deepseek-textSecondary'}`}><group.icon size={14} className="shrink-0" /><span>{group.label}</span><ChevronDown size={12} className={`transition-transform ${expanded === group.id ? 'rotate-180' : ''}`} /></button>
      {expanded === group.id && createPortal(<div ref={menuRef} role="menu" aria-label={group.label} style={position} onKeyDown={event => {
        if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
        event.preventDefault();
        const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('button'));
        const current = buttons.indexOf(document.activeElement as HTMLButtonElement);
        const index = event.key === 'Home' ? 0 : event.key === 'End' ? buttons.length - 1 : (current + (event.key === 'ArrowDown' ? 1 : buttons.length - 1)) % buttons.length;
        buttons[index]?.focus();
      }} className="fixed z-[10010] max-h-[min(460px,80vh)] w-56 overflow-y-auto rounded-lg border border-deepseek-border bg-deepseek-input p-1 shadow-elev-lg animate-fade-in">
        {group.items.map(item => <button type="button" role="menuitem" key={item.label} onClick={() => { item.action(); setExpanded(null); }} className={menuItemClass}><item.icon size={15} className="shrink-0 text-deepseek-textSecondary" />{item.label}</button>)}
      </div>, document.body)}
    </div>)}
  </div>;
  return <nav aria-label={t('sidebar.mainNavigation')} className="space-y-0.5 mb-2">
    <button type="button" aria-label={t('sidebar.newChat')} title={collapsed ? t('sidebar.newChat') : undefined} onClick={onNewChat}
      className={collapsed
        ? 'mb-1 flex h-8 w-full items-center justify-center rounded-md text-deepseek-navActive transition-colors hover:bg-deepseek-hover hover:text-deepseek-text'
        : 'mb-1.5 flex h-9 w-full items-center gap-2 rounded-lg border border-deepseek-border bg-deepseek-input px-2.5 text-[13px] font-medium text-deepseek-text shadow-xs transition-colors hover:border-deepseek-borderStrong hover:bg-deepseek-bg'}>
      <SquarePen size={16} className={collapsed ? 'shrink-0' : 'shrink-0 text-accent'} />{!collapsed && t('sidebar.newChat')}
    </button>
    <button type="button" aria-label={t('sidebar.search')} title={collapsed ? `${t('sidebar.search')} (${SEARCH_SHORTCUT_LABEL})` : undefined} onClick={onSearch} className={rowClass}>
      <Search size={16} className="shrink-0" />
      {!collapsed && <><span className="flex-1">{t('sidebar.search')}</span><kbd className="kbd">{SEARCH_SHORTCUT_LABEL}</kbd></>}
    </button>
    {toolbar && createPortal(groups, toolbar)}
    {collapsed && <button type="button" aria-label={t('sidebar.projects')} title={t('sidebar.projects')} onClick={() => navigate('/projects')} className={rowClass}><Folder size={16} /></button>}
  </nav>;
}
