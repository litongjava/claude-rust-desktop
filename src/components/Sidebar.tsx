import React, { useState, useEffect, useRef } from 'react';
import { useNavigate, useLocation } from 'react-router-dom';
import { useStreamingStore } from '../stores/useStreamingStore';
import { useWorkspaceModeStore } from '../stores/useWorkspaceModeStore';
import { useGeneralSettingsStore } from '../stores/useGeneralSettingsStore';
import { useI18n } from '../hooks/useI18n';
import { isRightSidebarRoute } from '../stores/useRightSidebarStore';
import { OPEN_PANEL_EVENT } from '../features/rightSidebar/useRightSidebarController';
import { useProjectStore } from '../stores/useProjectStore';
import { IconCode } from './Icons';
import { ChevronsUpDown, Settings, HelpCircle, LogOut, Shield, X, Home, Server, Download, Loader2 } from 'lucide-react';
import Modal from './ui/Modal';
import DeepSeekCodeLogo from './DeepSeekCodeLogo';
import { getConversations, getUser, getUserUsage, logout, getUserProfile } from '../api';

import SearchModal from './SearchModal';
import SidebarNavigation, { SEARCH_SHORTCUT_LABEL } from './SidebarNavigation';
import SidebarProjects from '../features/project/SidebarProjects';
import SwarmCollaboration from './SwarmCollaboration';
import H5AccessPanel from './H5AccessPanel';
import IMIntegrationPanel from './IMIntegrationPanel';
import AgentExecutionView from './AgentExecutionView';
import KnowledgePanel from './KnowledgePanel';
import AppStudioPanel from './AppStudioPanel';
import GitHubHubPanel from './GitHubHubPanel';
import LivePreviewRenderer from './LivePreviewRenderer';
import { bridgeOrigin, connectionMode, isMobileApp, isTauriApp, logoutFromServer, requestServerLogin, serverAccount, switchToLocalEngine } from '../services/bridgeConnection';

interface SidebarProps {
  isCollapsed: boolean;
  /** Phones: a drawer over the content that disappears when collapsed. */
  overlay?: boolean;
  toggleSidebar: () => void;
  refreshTrigger: number;
  onNewChatClick?: () => void;
  onOpenSettings?: () => void;
  onCloseOverlays?: () => void;
  titleBarHeight?: number;
  activeConversationId?: string;
  showHelpModal: boolean;
  onHelpModalChange: (open: boolean) => void;
}

export const SIDEBAR_WIDTH = 272;
export const SIDEBAR_COLLAPSED_WIDTH = 52;

const Sidebar = ({ overlay = false, isCollapsed, toggleSidebar, refreshTrigger, onNewChatClick, onOpenSettings, onCloseOverlays, titleBarHeight, activeConversationId, showHelpModal, onHelpModalChange: setShowHelpModal }: SidebarProps) => {
  const { t } = useI18n();
  const showCodingView = useGeneralSettingsStore(state => state.showCodingView);
  const navigate = useNavigate();
  const location = useLocation();
  const [chats, setChats] = useState<any[]>([]);
  const chatRequest = useRef(0);
  const [userUser, setUserUser] = useState<any>(null);
  const [showUserMenu, setShowUserMenu] = useState(false);
  const [showLogoutConfirm, setShowLogoutConfirm] = useState(false);
  const [userMenuPos, setUserMenuPos] = useState<{ bottom: number; left: number } | null>(null);
  const [planName, setPlanName] = useState('');
  const planKeys: Record<string, string> = {
    '体验包': 'sidebar.trailPlan',
    '基础月卡': 'sidebar.proPlan',
    '专业月卡': 'sidebar.maxX5Plan',
    '尊享月卡': 'sidebar.maxX20Plan',
  };
  const planLabel = planName ? (planKeys[planName] ? t(planKeys[planName]) : planName) : t('sidebar.freePlan');
  const [usageData, setUsageData] = useState<{ token_used: number; token_quota: number } | null>(null);
  const [isAdmin, setIsAdmin] = useState(false);
  const [showSearch, setShowSearch] = useState(false);
  const activeTab = useWorkspaceModeStore(s => s.mode);
  const activeSection = activeTab === 'code' ? 'code' : 'home';
  const lastHomeMode = useWorkspaceModeStore(s => s.lastHomeMode);
  const setActiveTab = useWorkspaceModeStore(s => s.setMode);
  const [showSwarm, setShowSwarm] = useState(false);
  const [streamingIds, setStreamingIds] = useState<Set<string>>(new Set(useStreamingStore.getState().streamingIds));
  const [updateStatus, setUpdateStatus] = useState<{ type: string; version?: string; percent?: number } | null>(null);
  // Bridge connection status
  const [bridgePort, setBridgePort] = useState<number | null>(null);
  const [bridgeHealthy, setBridgeHealthy] = useState(false);
  useEffect(() => {
    import('../api').then(({ detectBridgePort }) => {
      detectBridgePort().then(port => {
        setBridgePort(port);
        fetch(`${bridgeOrigin()}/health`).then(r => setBridgeHealthy(r.ok)).catch(() => setBridgeHealthy(false));
      });
    });
  }, []);

  // New states for tool panels; the browser lives in the right sidebar's Browser tab.
  const [showH5Panel, setShowH5Panel] = useState(false);
  const [showIMPanel, setShowIMPanel] = useState(false);
  const [showAgentView, setShowAgentView] = useState(false);
  const [showLivePreview, setShowLivePreview] = useState(false);
  const [showKnowledgePanel, setShowKnowledgePanel] = useState(false);
  const [showGitHubHub, setShowGitHubHub] = useState(false);
  const [showAppStudio, setShowAppStudio] = useState(false);

  const openPanel = (panel: 'browser' | 'h5' | 'im' | 'terminal' | 'agent' | 'preview' | 'knowledge' | 'github' | 'appstudio') => {
    setShowH5Panel(panel === 'h5' ? !showH5Panel : false);
    setShowIMPanel(panel === 'im' ? !showIMPanel : false);
    setShowAgentView(panel === 'agent' ? !showAgentView : false);
    setShowLivePreview(panel === 'preview' ? !showLivePreview : false);
    setShowKnowledgePanel(panel === 'knowledge' ? !showKnowledgePanel : false);
    setShowGitHubHub(panel === 'github' ? !showGitHubHub : false);
    setShowAppStudio(panel === 'appstudio' ? !showAppStudio : false);
    if (panel === 'browser' || panel === 'terminal') {
      // The right sidebar only exists on chat views; go Home from full-page routes.
      if (!isRightSidebarRoute(location.pathname)) navigate('/');
      window.dispatchEvent(new CustomEvent(OPEN_PANEL_EVENT, { detail: { panel } }));
    }
  };

  useEffect(() => {
    let prevSize = useStreamingStore.getState().streamingIds.size;
    const handler = () => {
      const newIds = new Set(useStreamingStore.getState().streamingIds);
      setStreamingIds(newIds);
      if (newIds.size < prevSize) {
        setTimeout(() => fetchPlan(), 1500);
      }
      prevSize = newIds.size;
    };
    window.addEventListener('streaming-change', handler);
    return () => window.removeEventListener('streaming-change', handler);
  }, []);

  // Search belongs to the page it was opened on; leaving the page closes it.
  useEffect(() => { setShowSearch(false); }, [location.pathname, location.search]);

  // Ctrl/Cmd+K opens conversation search from anywhere.
  useEffect(() => {
    const handler = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && !event.shiftKey && !event.altKey && event.key.toLowerCase() === 'k') {
        event.preventDefault();
        setShowSearch(open => !open);
      }
    };
    window.addEventListener('keydown', handler);
    return () => window.removeEventListener('keydown', handler);
  }, []);

  // Auto-open panels on request from streaming callbacks
  useEffect(() => {
    const handler = (e: Event) => {
      const detail = (e as CustomEvent).detail;
      // Browser requests are handled by the right sidebar (useRightSidebarController).
      if (detail?.panel === 'preview') { setShowLivePreview(true); }
    };
    window.addEventListener(OPEN_PANEL_EVENT, handler as EventListener);
    return () => window.removeEventListener(OPEN_PANEL_EVENT, handler as EventListener);
  }, []);

  // Escape key closes any open panel
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (showH5Panel) setShowH5Panel(false);
        if (showIMPanel) setShowIMPanel(false);
        if (showAgentView) setShowAgentView(false);
        if (showLivePreview) setShowLivePreview(false);
        if (showKnowledgePanel) setShowKnowledgePanel(false);
        if (showGitHubHub) setShowGitHubHub(false);
        if (showAppStudio) setShowAppStudio(false);
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [showH5Panel, showIMPanel, showAgentView, showLivePreview, showKnowledgePanel, showGitHubHub, showAppStudio]);

  const scrollRef = useRef<HTMLDivElement>(null);
  const userMenuRef = useRef<HTMLDivElement>(null);
  const userBtnRef = useRef<HTMLButtonElement>(null);

  const handleNewChat = () => {
    const { currentProjectId, pendingProjectId } = useProjectStore.getState();
    const projectId = location.pathname.startsWith('/chat/') ? currentProjectId : pendingProjectId;
    if (onNewChatClick) onNewChatClick();
    navigate('/', { state: projectId ? { createdProjectId: projectId } : null });
  };

  const NAV_ROUTES: Record<string, () => void> = {
    Chats: () => navigate('/chats'),
    Projects: () => navigate('/projects'),
    Artifacts: () => navigate('/artifacts'),
    Design: () => navigate('/design'),
    Memory: () => navigate('/memory'),
    Code: () => navigate('/code'),
  };

  const handleNavClick = (label: string) => {
    NAV_ROUTES[label]?.();
  };

  useEffect(() => {
    setUserUser(getUser());
    fetchChats();
    fetchPlan();
    getUserProfile().then((data: any) => {
      const p = data?.user || data;
      if (p?.role === 'admin' || p?.role === 'superadmin') setIsAdmin(true);
      if (p?.nickname || p?.full_name) {
        setUserUser((prev: any) => ({ ...prev, ...p }));
      }
    }).catch(() => { });

    // 监听标题更新事件
    const handleTitleUpdate = () => {
      fetchChats();
    };

    // 监听新对话创建事件
    const handleConversationCreated = () => {
      fetchChats();
    };

    // 监听对话删除事件
    const handleConversationDeleted = () => {
      fetchChats();
    };

    // 监听对话更新事件（新消息添加、标题更新等）
    const handleConversationUpdated = () => {
      fetchChats();
    };

    // 监听用户资料更新事件
    const handleProfileUpdate = () => {
      setUserUser(getUser());
      getUserProfile().then((data: any) => {
        const p = data?.user || data;
        if (p?.role === 'admin' || p?.role === 'superadmin') setIsAdmin(true);
        if (p?.nickname || p?.full_name) {
          setUserUser((prev: any) => ({ ...prev, ...p }));
        }
      }).catch(() => { });
    };

    window.addEventListener('conversationTitleUpdated', handleTitleUpdate);
    window.addEventListener('conversationCreated', handleConversationCreated);
    window.addEventListener('conversationDeleted', handleConversationDeleted);
    window.addEventListener('conversationUpdated', handleConversationUpdated);
    window.addEventListener('userProfileUpdated', handleProfileUpdate);
    window.addEventListener('focus', fetchChats);

    return () => {
      chatRequest.current += 1;
      window.removeEventListener('conversationTitleUpdated', handleTitleUpdate);
      window.removeEventListener('conversationCreated', handleConversationCreated);
      window.removeEventListener('conversationDeleted', handleConversationDeleted);
      window.removeEventListener('conversationUpdated', handleConversationUpdated);
      window.removeEventListener('userProfileUpdated', handleProfileUpdate);
      window.removeEventListener('focus', fetchChats);
    };
  }, [refreshTrigger]);

  const fetchChats = async () => {
    const request = ++chatRequest.current;
    try {
      const data = await getConversations();
      if (request !== chatRequest.current) return;
      if (Array.isArray(data)) {
        setChats(data);
      }
    } catch (e) {
      console.error("Failed to fetch chats", e);
    }
  };

  const fetchPlan = async () => {
    try {
      const data = await getUserUsage();
      setUsageData({
        token_used: Number(data?.token_used) || 0,
        token_quota: Number(data?.token_quota) || 0,
      });
      setPlanName(data.plan?.name || '');
    } catch (e) {
      // 获取失败保持默认
    }
  };

  // Close menu when clicking outside
  useEffect(() => {
    const handleClickOutside = (event: MouseEvent) => {
      // 忽略用户按钮本身的点击（由按钮 onClick 处理）
      if (userBtnRef.current && userBtnRef.current.contains(event.target as Node)) {
        return;
      }
      if (userMenuRef.current && !userMenuRef.current.contains(event.target as Node)) {
        setShowUserMenu(false);
      }
    };

    // Close on scroll
    const handleScroll = () => {
      if (showUserMenu) setShowUserMenu(false);
    };

    if (showUserMenu) {
      document.addEventListener('click', handleClickOutside);
      // Attach scroll listener to the sidebar scroll container
      const scrollEl = scrollRef.current;
      scrollEl?.addEventListener('scroll', handleScroll, true);
      window.addEventListener('resize', handleScroll);
    }

    return () => {
      document.removeEventListener('click', handleClickOutside);
      const scrollEl = scrollRef.current;
      scrollEl?.removeEventListener('scroll', handleScroll, true);
      window.removeEventListener('resize', handleScroll);
    };
  }, [showUserMenu]);

  // On a server with accounts the signed-in account names the user.
  const account = serverAccount();
  const accountUser = account?.accounts ? account.user : null;
  const accountLabel = account?.accounts
    ? (accountUser ? t(accountUser.role === 'admin' ? 'accounts.admin' : 'accounts.member') : t('accounts.ownerTitle'))
    : null;
  const displayName = accountUser?.username || userUser?.display_name || userUser?.full_name || userUser?.nickname || t('sidebar.user');
  const selfHosted = localStorage.getItem('user_mode') === 'selfhosted';
  const panelTop = titleBarHeight || 44;
  const sidebarWidth = isCollapsed ? SIDEBAR_COLLAPSED_WIDTH : SIDEBAR_WIDTH;
  const showUpdate = !!updateStatus && !isCollapsed && ['available', 'progress', 'downloaded'].includes(updateStatus.type);
  const menuItemClass = 'flex h-8 w-full items-center gap-2.5 rounded-md px-2 text-[13px] text-deepseek-text transition-colors hover:bg-deepseek-hover';
  // Tool panels slide out next to the sidebar and share one frame.
  const toolPanels: { open: boolean; width: string; surface?: 'sidebar'; node: React.ReactNode }[] = [
    { open: showH5Panel, width: 'min(500px, 50vw)', surface: 'sidebar', node: <H5AccessPanel conversationId={activeConversationId || ''} onOpenChange={(open) => { if (!open) setShowH5Panel(false); }} /> },
    { open: showIMPanel, width: 'min(500px, 50vw)', surface: 'sidebar', node: <IMIntegrationPanel onClose={() => setShowIMPanel(false)} /> },
    { open: showCodingView && showAgentView, width: 'min(420px, 40vw)', node: <AgentExecutionView onClose={() => setShowAgentView(false)} /> },
    { open: showLivePreview, width: 'min(520px, 50vw)', node: <LivePreviewRenderer onClose={() => setShowLivePreview(false)} /> },
    { open: showKnowledgePanel, width: 'min(700px, 55vw)', node: <KnowledgePanel onClose={() => setShowKnowledgePanel(false)} /> },
    { open: showGitHubHub, width: 'min(650px, 50vw)', node: <GitHubHubPanel onClose={() => setShowGitHubHub(false)} /> },
    { open: showAppStudio, width: 'min(900px, 65vw)', node: <AppStudioPanel onClose={() => setShowAppStudio(false)} /> },
  ];

  return (
    <>
      <aside
        aria-label={t('sidebar.mainNavigation')}
        className={`h-dvh bg-deepseek-sidebar border-r border-deepseek-border flex-shrink-0 text-deepseek-text antialiased flex flex-col transition-[width] duration-200 ease-out overflow-hidden ${overlay ? 'fixed left-0 top-0 z-50 shadow-elev-xl' : 'relative'}`}
        style={{
          paddingTop: `${panelTop}px`,
          width: overlay ? (isCollapsed ? '0px' : `min(${SIDEBAR_WIDTH}px, 85vw)`) : `${sidebarWidth}px`,
          borderRightWidth: overlay && isCollapsed ? 0 : undefined,
        }}
      >
        {overlay && !isCollapsed && <div className="flex shrink-0 items-center justify-between px-3 py-1 border-b border-deepseek-border">
          <span className="flex items-center gap-2 text-sm font-semibold"><span className="h-5 w-5"><DeepSeekCodeLogo color="var(--bg-deepseek-accent)" /></span>DeepSeek Code</span>
          <button type="button" aria-label={t('common.close')} onClick={toggleSidebar} className="flex h-11 w-11 items-center justify-center rounded-lg hover:bg-deepseek-hover"><X size={20} /></button>
        </div>}
        {!isCollapsed && (
          <div className="flex-shrink-0 px-3 pt-3">
            <div className="segmented" role="group" aria-label={t('sidebar.workspaceMode')}>
              {[
                { id: 'home' as const, icon: <Home size={14} />, label: t('sidebar.homeMode') },
                { id: 'code' as const, icon: <IconCode size={14} />, label: t('sidebar.code') },
              ].map(tab => (
                <button key={tab.id} type="button" aria-pressed={activeSection === tab.id}
                  onClick={() => {
                    if (tab.id === activeSection) return;
                    setActiveTab(tab.id === 'code' ? 'code' : lastHomeMode);
                    handleNewChat();
                  }}
                  className="segmented-item flex-1 px-1.5">
                  {tab.icon}{tab.label}
                </button>
              ))}
            </div>
          </div>
        )}
        <div className={`shrink-0 pt-3 ${isCollapsed ? 'px-2' : 'px-3'}`}>
          <SidebarNavigation collapsed={isCollapsed} onNewChat={handleNewChat} onSearch={() => setShowSearch(true)} onPanel={panel => openPanel(panel as Parameters<typeof openPanel>[0])} onNavigate={handleNavClick} onSwarm={() => setShowSwarm(true)} />
        </div>
        <div ref={scrollRef} className="flex min-h-0 flex-1 flex-col overflow-hidden px-2 pb-2">
          {!isCollapsed && <SidebarProjects chats={chats} streamingIds={streamingIds} onOpenChat={id => { onCloseOverlays?.(); navigate(`/chat/${id}`); }} />}
        </div>

        {showUpdate && updateStatus && (
          <div className="mx-3 mb-2">
            {(updateStatus.type === 'available' || updateStatus.type === 'progress') && (
              <div className="flex items-center gap-2.5 rounded-lg border border-deepseek-border bg-deepseek-input px-3 py-2.5">
                <Loader2 size={15} className="shrink-0 animate-spin text-accent" />
                <div className="min-w-0 flex-1">
                  <div className="text-[12px] leading-tight text-deepseek-textSecondary">
                    {t('sidebar.updateDownloading')}{updateStatus.percent != null ? ` ${updateStatus.percent}%` : ''}
                  </div>
                  {updateStatus.percent != null && (
                    <div className="mt-1.5 h-1 overflow-hidden rounded-full bg-deepseek-hover">
                      <div className="h-full rounded-full bg-accent transition-all duration-300" style={{ width: `${updateStatus.percent}%` }} />
                    </div>
                  )}
                </div>
              </div>
            )}
            {updateStatus.type === 'downloaded' && (
              <div className="rounded-lg border border-deepseek-border bg-deepseek-input p-3">
                <div className="mb-1 flex items-center gap-2">
                  <Download size={15} className="shrink-0 text-accent" />
                  <div className="text-[13px] font-medium leading-tight text-deepseek-text">{t('sidebar.updatedTo')} {updateStatus.version}</div>
                </div>
                <div className="mb-2.5 ml-6 text-[12px] text-deepseek-textSecondary">{t('sidebar.relaunchToApply')}</div>
                <button
                  type="button"
                  onClick={() => { import('../utils/tauriAPI').then(m => m.tauriAPI.installUpdate()); }}
                  className="h-8 w-full rounded-md bg-accent text-[13px] font-medium text-accent-on transition-colors hover:bg-accent-hover"
                >
                  {t('sidebar.relaunch')}
                </button>
              </div>
            )}
          </div>
        )}

        {/* Account */}
        <div className={`mt-auto flex-shrink-0 border-t border-deepseek-border ${isCollapsed ? 'px-1.5 py-2' : 'p-2'}`}>
          <button
            ref={userBtnRef}
            type="button"
            aria-haspopup="menu"
            aria-expanded={showUserMenu}
            title={isCollapsed ? displayName : undefined}
            onClick={() => {
              if (!showUserMenu && userBtnRef.current) {
                const rect = userBtnRef.current.getBoundingClientRect();
                setUserMenuPos({ bottom: window.innerHeight - rect.top + 6, left: rect.left });
              }
              setShowUserMenu(!showUserMenu);
            }}
            className={`flex w-full items-center gap-2.5 overflow-hidden whitespace-nowrap rounded-lg transition-colors hover:bg-deepseek-hover ${isCollapsed ? 'justify-center p-1.5' : 'px-2 py-1.5'} ${showUserMenu ? 'bg-deepseek-hover' : ''}`}
          >
            <span className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-full bg-deepseek-avatar text-[13px] font-semibold text-deepseek-avatarText">
              {displayName.charAt(0).toUpperCase()}
            </span>
            {!isCollapsed && (
              <>
                <span className="min-w-0 flex-1 text-left">
                  <span className="block truncate text-[13px] font-medium leading-tight text-deepseek-text">{displayName}</span>
                  {accountLabel || selfHosted ? (
                    <span className="mt-0.5 block text-[12px] leading-tight text-deepseek-textTertiary">{accountLabel || t('sidebar.selfHosted')}</span>
                  ) : usageData && usageData.token_quota > 0 ? (
                    <span className="mt-1 block pr-2">
                      <span className="block h-1 w-full overflow-hidden rounded-full bg-deepseek-btnHover">
                        <span
                          className="block h-full rounded-full bg-accent transition-[width] duration-300"
                          style={{ width: `${Math.min(100, (usageData.token_used / usageData.token_quota) * 100)}%` }}
                        />
                      </span>
                      <span className="mt-1 block text-[10px] leading-none tabular-nums text-deepseek-textTertiary">
                        ${usageData.token_used.toFixed(2)} / ${usageData.token_quota.toFixed(2)}
                      </span>
                    </span>
                  ) : (
                    <span className="mt-0.5 block text-[12px] leading-tight text-deepseek-textTertiary">{planLabel}</span>
                  )}
                </span>
                <ChevronsUpDown size={14} className="ml-1 shrink-0 text-deepseek-textTertiary" />
              </>
            )}
          </button>

          {showUserMenu && userMenuPos && (
            <div ref={userMenuRef} role="menu" className="fixed z-[60] w-[240px] rounded-lg border border-deepseek-border bg-deepseek-input p-1 shadow-elev-lg animate-fade-in"
              style={{ bottom: `${userMenuPos.bottom}px`, left: `${userMenuPos.left}px` }}
            >
              <div className="flex items-center gap-2.5 px-2 py-2">
                <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-deepseek-avatar text-[13px] font-semibold text-deepseek-avatarText">{displayName.charAt(0).toUpperCase()}</span>
                <span className="min-w-0">
                  <span className="block truncate text-[13px] font-medium text-deepseek-text">{displayName}</span>
                  <span className="block truncate text-[12px] text-deepseek-textTertiary">{accountLabel || userUser?.email || (selfHosted ? t('sidebar.selfHosted') : planLabel)}</span>
                </span>
              </div>
              <div className="my-1 h-px bg-deepseek-border" />
              <button type="button" role="menuitem" onClick={() => { setShowUserMenu(false); onOpenSettings?.(); }} className={menuItemClass}>
                <Settings size={15} className="text-deepseek-textSecondary" />
                <span className="flex-1 text-left">{t('sidebar.settings')}</span>
              </button>
              {isAdmin && !selfHosted && (
                <button type="button" role="menuitem" className={menuItemClass} onClick={() => { setShowUserMenu(false); navigate('/admin'); }}>
                  <Shield size={15} className="text-deepseek-textSecondary" />
                  <span className="flex-1 text-left">{t('sidebar.adminPanel')}</span>
                </button>
              )}
              {isTauriApp && (
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setShowUserMenu(false);
                    if (connectionMode() === 'web') { switchToLocalEngine(); window.location.reload(); }
                    else requestServerLogin();
                  }}
                  className={menuItemClass}
                >
                  <Server size={15} className="text-deepseek-textSecondary" />
                  <span className="flex-1 text-left">{connectionMode() === 'web' ? (isMobileApp ? t('serverLogin.useThisPhone') : t('serverLogin.useThisComputer')) : t('serverLogin.connectServer')}</span>
                </button>
              )}
              <button type="button" role="menuitem" onClick={() => { setShowUserMenu(false); setShowHelpModal(true); }} className={menuItemClass}>
                <HelpCircle size={15} className="text-deepseek-textSecondary" />
                <span className="flex-1 text-left">{t('sidebar.getHelp')}</span>
              </button>
              <div className="my-1 h-px bg-deepseek-border" />
              <button type="button" role="menuitem" onClick={() => { setShowUserMenu(false); setShowLogoutConfirm(true); }} className={`${menuItemClass} hover:text-danger`}>
                <LogOut size={15} className="text-deepseek-textSecondary" />
                <span className="flex-1 text-left">{t('sidebar.logout')}</span>
              </button>
            </div>
          )}
        </div>
      </aside>

      <SearchModal
        isOpen={showSearch}
        onClose={() => setShowSearch(false)}
        chats={chats}
      />

      {toolPanels.map((panel, index) => panel.open && !isCollapsed && (
        <div
          key={index}
          className={`fixed z-40 flex flex-col overflow-hidden rounded-r-xl border border-l-0 border-deepseek-border shadow-elev-xl animate-fade-in ${panel.surface === 'sidebar' ? 'bg-deepseek-sidebar' : 'bg-deepseek-bg'}`}
          style={{ top: `${panelTop}px`, left: `${SIDEBAR_WIDTH}px`, width: panel.width, height: `calc(100vh - ${panelTop}px)` }}
        >
          {panel.node}
        </div>
      ))}

      <Modal isOpen={showSwarm} onClose={() => setShowSwarm(false)} size="lg" title={t('sidebar.swarmCollaboration')}>
        <SwarmCollaboration />
      </Modal>

      <Modal isOpen={showLogoutConfirm} onClose={() => setShowLogoutConfirm(false)} size="sm" title={t('sidebar.logoutConfirm')}
        footer={<>
          <button type="button" onClick={() => setShowLogoutConfirm(false)} className="btn btn-secondary">
            {t('sidebar.cancelLogout')}
          </button>
          <button type="button" onClick={() => {
            setShowLogoutConfirm(false);
            if (account?.accounts) logoutFromServer().then(() => window.location.reload());
            else logout();
          }} className="h-9 rounded-md bg-danger px-3.5 text-[13px] font-medium text-white transition-colors hover:bg-danger-hover">
            {t('sidebar.confirmLogout')}
          </button>
        </>}
      >
        <p className="text-[13px] leading-relaxed text-deepseek-textSecondary">{t('sidebar.logoutMessage')}</p>
      </Modal>

      {showHelpModal && <Modal isOpen onClose={() => setShowHelpModal(false)} size="sm" title={t('sidebar.supportTitle')}
        footer={<button type="button" onClick={() => setShowHelpModal(false)} className="btn btn-secondary">{t('sidebar.close')}</button>}
      >
        <div className="mb-4 divide-y divide-deepseek-border rounded-lg border border-deepseek-border text-[13px]">
          <div className="flex items-center justify-between gap-4 px-3 py-2.5">
            <span className="flex items-center gap-2 font-medium text-deepseek-text"><span className="h-4 w-4"><DeepSeekCodeLogo color="var(--bg-deepseek-accent)" /></span>DeepSeek Code</span>
            <span className="tabular-nums text-deepseek-textSecondary">v{__APP_VERSION__}</span>
          </div>
          <div className="flex items-center justify-between gap-4 px-3 py-2.5">
            <span className="text-deepseek-textSecondary">Bridge</span>
            <span className="flex items-center gap-2 tabular-nums text-deepseek-text">
              <span className={`h-1.5 w-1.5 rounded-full ${bridgeHealthy ? 'bg-success' : 'bg-warning'}`} />
              {bridgePort ? `:${bridgePort}` : 'Connecting...'}
            </span>
          </div>
          <div className="flex items-center justify-between gap-4 px-3 py-2.5">
            <span className="text-deepseek-textSecondary">{t('sidebar.search')}</span>
            <kbd className="kbd">{SEARCH_SHORTCUT_LABEL}</kbd>
          </div>
        </div>
        <p className="mb-2 text-[13px] text-deepseek-textSecondary">{t('sidebar.supportQQLabel')}</p>
        <div className="select-all rounded-lg bg-deepseek-subtle px-4 py-3 text-center text-[18px] font-semibold tabular-nums tracking-wide text-deepseek-text">
          629466903
        </div>
      </Modal>}
    </>
  );
};

export default Sidebar;
