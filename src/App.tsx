import React, { useState, useEffect, useCallback, useRef } from 'react';
import { loginEnabled } from './utils/login';
import { HashRouter, Routes, Route, Navigate, useLocation, useNavigate } from 'react-router-dom';
import { BellRing, ArrowLeft, ArrowRight, GitBranch, BarChart3, HelpCircle, ZoomIn } from 'lucide-react';
import Modal from './components/ui/Modal';
import Sidebar from './components/Sidebar';
import AppTitleBar, { WindowFrame } from './components/AppTitleBar';
import MainContent from './components/MainContent';
import { IconSidebarToggle } from './components/Icons';
import { updateConversation, deleteConversation, exportConversation, getUnreadAnnouncements, markAnnouncementRead, getSystemStatus, detectBridgePort } from './api';
import GitBashRequiredModal from './components/GitBashRequiredModal';
import Auth from './components/Auth';
import SettingsPage from './components/SettingsPage';
import SearchStartupReminder from './components/SearchStartupReminder';
import AgentPanel from './components/AgentPanel';
import { useGeneralSettingsStore } from './stores/useGeneralSettingsStore';
import AnalyticsPanel from './components/AnalyticsPanel';
import UpgradePlan from './components/UpgradePlan';
import CodeWorkspace from './components/CodeWorkspace';
import ArtifactsPage from './components/ArtifactsPage';
import { DocumentInfo } from './components/DocumentCard';
import AdminLayout from './components/admin/AdminLayout';
import AdminDashboard from './components/admin/AdminDashboard';
import AdminKeyPool from './components/admin/AdminKeyPool';
import AdminUsers from './components/admin/AdminUsers';
import AdminPlans from './components/admin/AdminPlans';
import AdminRedemption from './components/admin/AdminRedemption';
import AdminModels from './components/admin/AdminModels';
import AdminAnnouncements from './components/admin/AdminAnnouncements';
import ChatsPage from './components/ChatsPage';
import CustomizePage from './components/CustomizePage';
import ProjectsPage from './components/ProjectsPage';
import { ErrorBoundary } from './components/ErrorBoundary';
import DesignPage from './components/DesignPage';
import { FileMemoryPanel } from './components/FileMemoryPanel';
import { tauriAPI } from './utils/tauriAPI';
import ChatHeader from './components/ChatHeader';
import Tooltip from './components/ui/Tooltip';
import { useUIStore } from './stores';
import { useI18n } from './hooks/useI18n';
import { useNarrowScreen } from './hooks/useNarrowScreen';
import RightPanelSlot from './features/rightSidebar/RightPanelSlot';
import RightSidebarToggle from './features/rightSidebar/RightSidebarToggle';
import { useRightSidebarController } from './features/rightSidebar/useRightSidebarController';
import { isRightSidebarRoute } from './stores/useRightSidebarStore';
import { hasNativeDesktop } from './services/bridgeConnection';

const isTauri = hasNativeDesktop();

const Layout = () => {
  const { t } = useI18n();
  const [unreadAnnouncements, setUnreadAnnouncements] = useState<Array<{ id: number; title: string; content: string; created_at: string; updated_at?: string }>>([]);
  const [activeAnnouncementId, setActiveAnnouncementId] = useState<number | null>(null);
  const [isMarkingAnnouncementRead, setIsMarkingAnnouncementRead] = useState(false);
  const isSidebarCollapsed = useUIStore(s => s.sidebarCollapsed);
  const setIsSidebarCollapsed = useUIStore(s => s.setSidebarCollapsed);
  const [refreshTrigger, setRefreshTrigger] = useState(0);
  const [newChatKey, setNewChatKey] = useState(0);
  const [authChecked, setAuthChecked] = useState(false);
  const [authValid, setAuthValid] = useState(true);
  const [showHelpModal, setShowHelpModal] = useState(false);

  // Check auth validity on mount
  useEffect(() => {
    if (!loginEnabled || !isTauri) {
      setAuthChecked(true);
      setAuthValid(true);
      return;
    }
    const mode = localStorage.getItem('user_mode');
    // selfhosted mode: always valid (user brings their own key)
    if (!mode || mode === 'selfhosted') {
      setAuthChecked(true);
      setAuthValid(true);
      return;
    }
    // clawparrot mode: need gateway credentials
    const hasGatewayKey = !!(localStorage.getItem('ANTHROPIC_API_KEY') && localStorage.getItem('gateway_user'));
    setAuthValid(hasGatewayKey);
    setAuthChecked(true);
  }, []);
  const setShowUpgrade = useUIStore(s => s.setShowUpgrade);
  const setShowAgentPanel = useUIStore(s => s.setShowAgentPanel);
  const setShowAnalyticsPanel = useUIStore(s => s.setShowAnalyticsPanel);
  const showUpgrade = useUIStore(s => s.showUpgrade);
  const showAgentPanel = useUIStore(s => s.showAgentPanel);
  const showCodingView = useGeneralSettingsStore(s => s.showCodingView);
  useEffect(() => {
    const handler = (event: KeyboardEvent) => {
      if (showCodingView && event.ctrlKey && event.shiftKey && event.key.toLowerCase() === 'a') {
        event.preventDefault();
        setShowAgentPanel(true);
        setShowAnalyticsPanel(false);
      }
    };
    window.addEventListener('keydown', handler);
    return () => window.removeEventListener('keydown', handler);
  }, [showCodingView, setShowAgentPanel, setShowAnalyticsPanel]);
  const showAnalyticsPanel = useUIStore(s => s.showAnalyticsPanel);
  const [needsGitBash, setNeedsGitBash] = useState(false);

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // Only the request is retried, with backoff: a server whose status has no
    // `gitBash` (Linux, macOS) needs no check, and a slow link is not flooded.
    const check = async (attempt: number) => {
      let status: Awaited<ReturnType<typeof getSystemStatus>>;
      try {
        status = await getSystemStatus();
      } catch {
        if (!cancelled && attempt < 5) timer = setTimeout(() => check(attempt + 1), 1500 * 2 ** attempt);
        return;
      }
      if (!cancelled && status.gitBash?.required && !status.gitBash.found) setNeedsGitBash(true);
    };
    void check(0);
    return () => { cancelled = true; if (timer) clearTimeout(timer); };
  }, []);

  const [documentPanelDoc, setDocumentPanelDoc] = useState<DocumentInfo | null>(null);
  const [showArtifacts, setShowArtifacts] = useState(false);
  const [artifacts, setArtifacts] = useState<DocumentInfo[]>([]);
  const [documentPanelWidth, setDocumentPanelWidth] = useState(50);
  const [isChatMode, setIsChatMode] = useState(false);
  const [currentChatTitle, setCurrentChatTitle] = useState('');
  const sidebarWasCollapsedRef = useRef(false);
  const contentContainerRef = useRef<HTMLDivElement>(null);

  const [isMac, setIsMac] = useState(false);
  useEffect(() => {
    if (tauriAPI.isTauri) {
      tauriAPI.getPlatform().then((p) => setIsMac(p.os === 'darwin'));
      tauriAPI.showMainWindow();
    }
  }, []);

  const [titleBarHeight, setTitleBarHeight] = useState(44);

  const location = useLocation();
  const navigate = useNavigate();
  // On phones the sidebar is an overlay drawer: start closed and close it after navigating.
  const narrowScreen = useNarrowScreen();
  useEffect(() => {
    if (narrowScreen) setIsSidebarCollapsed(true);
  }, [narrowScreen, location.pathname, setIsSidebarCollapsed]);

  const [navHistory, setNavHistory] = useState<string[]>([location.pathname + location.search + location.hash]);
  const [navIndex, setNavIndex] = useState(0);
  const isNavAction = useRef(false);

  useEffect(() => {
    const fullPath = location.pathname + location.search;
    if (isNavAction.current) {
      isNavAction.current = false;
      return;
    }
    setNavHistory(prev => {
      const trimmed = prev.slice(0, navIndex + 1);
      if (trimmed[trimmed.length - 1] === fullPath) return trimmed;
      const next = [...trimmed, fullPath];
      setNavIndex(next.length - 1);
      return next;
    });
  }, [location.pathname, location.search]);

  const canGoBack = navIndex > 0;
  const canGoForward = navIndex < navHistory.length - 1;

  const handleNavBack = () => {
    if (!canGoBack) return;
    isNavAction.current = true;
    const newIndex = navIndex - 1;
    setNavIndex(newIndex);
    navigate(navHistory[newIndex]);
  };

  const handleNavForward = () => {
    if (!canGoForward) return;
    isNavAction.current = true;
    const newIndex = navIndex + 1;
    setNavIndex(newIndex);
    navigate(navHistory[newIndex]);
  };

  useEffect(() => {
    setShowUpgrade(false);
    if (documentPanelDoc || showArtifacts) {
      setDocumentPanelDoc(null);
      setShowArtifacts(false);
      setIsSidebarCollapsed(sidebarWasCollapsedRef.current);
    }
  }, [location.pathname]);

  useEffect(() => {
    const handler = () => { setShowUpgrade(true); };
    window.addEventListener('open-upgrade', handler);
    return () => window.removeEventListener('open-upgrade', handler);
  }, []);

  useEffect(() => {
    if (!isTauri) return;
    const mode = localStorage.getItem('user_mode');
    const hasGatewayKey = !!(localStorage.getItem('ANTHROPIC_API_KEY') && localStorage.getItem('gateway_user'));
    setAuthValid(!(mode === 'clawparrot' && !hasGatewayKey));
  }, [isTauri]);

  const loadUnreadAnnouncements = useCallback(async () => {
    try {
      const data = await getUnreadAnnouncements();
      setUnreadAnnouncements(Array.isArray(data?.announcements) ? data.announcements : []);
    } catch (err) {
      console.error('Failed to fetch announcements:', err);
    }
  }, []);

  useEffect(() => {
    if (!authValid) return;
    loadUnreadAnnouncements();
    const intervalId = window.setInterval(() => { loadUnreadAnnouncements(); }, 15000);
    const handleFocus = () => { loadUnreadAnnouncements(); };
    const handleVisibilityChange = () => { if (document.visibilityState === 'visible') { loadUnreadAnnouncements(); } };
    window.addEventListener('focus', handleFocus);
    document.addEventListener('visibilitychange', handleVisibilityChange);
    return () => {
      window.clearInterval(intervalId);
      window.removeEventListener('focus', handleFocus);
      document.removeEventListener('visibilitychange', handleVisibilityChange);
    };
  }, [authValid, loadUnreadAnnouncements]);

  useEffect(() => {
    if (unreadAnnouncements.length === 0) {
      if (activeAnnouncementId !== null) setActiveAnnouncementId(null);
      return;
    }
    if (activeAnnouncementId === null || !unreadAnnouncements.some(item => item.id === activeAnnouncementId)) {
      setActiveAnnouncementId(unreadAnnouncements[0].id);
    }
  }, [unreadAnnouncements, activeAnnouncementId]);

  const activeAnnouncement = unreadAnnouncements.find(item => item.id === activeAnnouncementId) || null;

  const handleAnnouncementRead = useCallback(async () => {
    if (!activeAnnouncement || isMarkingAnnouncementRead) return;
    setIsMarkingAnnouncementRead(true);
    try {
      await markAnnouncementRead(activeAnnouncement.id);
      setUnreadAnnouncements(prev => prev.filter(item => item.id !== activeAnnouncement.id));
    } catch (err: any) {
      alert(err?.message || t('shell.markReadFailed'));
    } finally {
      setIsMarkingAnnouncementRead(false);
    }
  }, [activeAnnouncement, isMarkingAnnouncementRead, t]);

  const refreshSidebar = () => { setRefreshTrigger(prev => prev + 1); };

  const handleNewChat = () => {
    setNewChatKey(prev => prev + 1);
    setRefreshTrigger(prev => prev + 1);
    setShowUpgrade(false);
    if (documentPanelDoc || showArtifacts) {
      setDocumentPanelDoc(null);
      setShowArtifacts(false);
      setIsSidebarCollapsed(sidebarWasCollapsedRef.current);
    }
  };

  const handleCreateSkillWithDeepSeek = () => {
    sessionStorage.setItem('prefill_input', '让我们一起使用你的 skill-creator skill 来创建一个 skill 吧。请先问我这个 skill 应该做什么。');
    handleNewChat();
    navigate('/');
  };

  const handleOpenDocument = useCallback((doc: DocumentInfo) => {
    if (!documentPanelDoc && !showArtifacts) {
      sidebarWasCollapsedRef.current = isSidebarCollapsed;
    }
    setShowArtifacts(false);
    setIsSidebarCollapsed(true);
    setDocumentPanelDoc(doc);
  }, [isSidebarCollapsed, documentPanelDoc, showArtifacts]);

  const handleCloseDocument = useCallback(() => {
    setDocumentPanelDoc(null);
    if (!showArtifacts) {
      setIsSidebarCollapsed(sidebarWasCollapsedRef.current);
    }
  }, [showArtifacts]);

  const handleArtifactsUpdate = useCallback((docs: DocumentInfo[]) => { setArtifacts(docs); }, []);

  const handleOpenArtifacts = useCallback(() => {
    if (showArtifacts) {
      setShowArtifacts(false);
      if (!documentPanelDoc) {
        setIsSidebarCollapsed(sidebarWasCollapsedRef.current);
      }
      return;
    }
    if (!documentPanelDoc) {
      sidebarWasCollapsedRef.current = isSidebarCollapsed;
    }
    setIsSidebarCollapsed(true);
    setShowArtifacts(true);
    setDocumentPanelDoc(null);
  }, [isSidebarCollapsed, documentPanelDoc, showArtifacts]);

  const handleCloseArtifacts = useCallback(() => {
    setShowArtifacts(false);
    setIsSidebarCollapsed(sidebarWasCollapsedRef.current);
  }, []);

  const closeDocumentAndArtifacts = useCallback(() => {
    setDocumentPanelDoc(null);
    setShowArtifacts(false);
    setIsSidebarCollapsed(sidebarWasCollapsedRef.current);
  }, [setIsSidebarCollapsed]);

  const rightSidebarAllowed = !showUpgrade && isRightSidebarRoute(location.pathname);
  const rightSidebar = useRightSidebarController({
    allowed: rightSidebarAllowed,
    otherPanelOpen: !!documentPanelDoc || showArtifacts,
    closeOtherPanels: closeDocumentAndArtifacts,
  });

  const handleChatModeChange = useCallback((isChat: boolean) => { setIsChatMode(isChat); }, []);
  const handleTitleChange = useCallback((title: string) => { setCurrentChatTitle(title); }, []);

  const [zoomLevel, setZoomLevel] = useState(() => {
    const saved = localStorage.getItem('app_zoom');
    return saved ? parseFloat(saved) : 1;
  });
  const [showZoomIndicator, setShowZoomIndicator] = useState(false);

  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && (e.key === '=' || e.key === '+')) {
        e.preventDefault();
        setZoomLevel(prev => {
          const next = Math.min(prev + 0.1, 2.0);
          localStorage.setItem('app_zoom', next.toString());
          return next;
        });
        setShowZoomIndicator(true);
        setTimeout(() => setShowZoomIndicator(false), 1500);
      }
      if ((e.ctrlKey || e.metaKey) && e.key === '-') {
        e.preventDefault();
        setZoomLevel(prev => {
          const next = Math.max(prev - 0.1, 0.5);
          localStorage.setItem('app_zoom', next.toString());
          return next;
        });
        setShowZoomIndicator(true);
        setTimeout(() => setShowZoomIndicator(false), 1500);
      }
      if ((e.ctrlKey || e.metaKey) && e.key === '0') {
        e.preventDefault();
        setZoomLevel(1);
        localStorage.setItem('app_zoom', '1');
        setShowZoomIndicator(true);
        setTimeout(() => setShowZoomIndicator(false), 1500);
      }
      if ((e.ctrlKey || e.metaKey) && e.key === '`') {
        e.preventDefault();
        window.dispatchEvent(new CustomEvent('request-open-panel', { detail: { panel: 'terminal' } }));
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, []);

  const titleButtonClass = 'flex items-center justify-center rounded-md p-1.5 text-deepseek-textSecondary transition-colors hover:bg-deepseek-hover hover:text-deepseek-text disabled:pointer-events-none disabled:text-deepseek-navDisabled';

  if (needsGitBash) {
    return <WindowFrame><GitBashRequiredModal onResolved={() => setNeedsGitBash(false)} /></WindowFrame>;
  }

  if (!authChecked) {
    return (
      <WindowFrame><div className="flex items-center justify-center w-full h-screen bg-deepseek-bg">
        <div className="text-deepseek-textSecondary text-[13px]">{t('shell.loading')}</div>
      </div></WindowFrame>
    );
  }
  if (!authValid) {
    return <WindowFrame><Auth /></WindowFrame>;
  }

  return (
    <>
      <div className="relative flex w-full h-dvh overflow-hidden bg-deepseek-bg font-sans antialiased" style={{ zoom: zoomLevel }}>
        {showZoomIndicator && (
          <div role="status" className="fixed bottom-6 left-1/2 -translate-x-1/2 z-[300] flex items-center gap-2 rounded-lg bg-deepseek-tooltipBg px-3 py-2 text-[13px] font-medium tabular-nums text-deepseek-tooltipText shadow-elev-lg animate-fade-in">
            <ZoomIn size={14} />
            {Math.round(zoomLevel * 100)}%
            <button type="button" onClick={() => { setZoomLevel(1); localStorage.setItem('app_zoom', '1'); }} className="ml-1 rounded-xs px-1.5 py-0.5 text-[11px] bg-white/15 hover:bg-white/25 dark:bg-black/10 dark:hover:bg-black/20 transition-colors">{t('shell.zoomReset')}</button>
          </div>
        )}
        <AppTitleBar height={titleBarHeight} trailing={
          <div className="h-full flex items-center gap-0.5 pr-2" style={{ pointerEvents: 'auto', WebkitAppRegion: 'no-drag' } as React.CSSProperties}>
            {!narrowScreen && (<>
              {showCodingView && <Tooltip content={`${t('shell.agentWorktree')} (Ctrl+Shift+A)`}><button type="button" aria-label={t('shell.agentWorktree')} onClick={() => { setShowAgentPanel(true); setShowAnalyticsPanel(false); }} className={titleButtonClass}><GitBranch size={16} strokeWidth={1.75} /></button></Tooltip>}
              <Tooltip content={t('shell.usage')}><button type="button" aria-label={t('shell.usage')} onClick={() => { setShowAnalyticsPanel(true); setShowAgentPanel(false); }} className={titleButtonClass}><BarChart3 size={16} strokeWidth={1.75} /></button></Tooltip>
              <Tooltip content={t('common.help')}><button type="button" aria-label={t('common.help')} aria-haspopup="dialog" aria-expanded={showHelpModal} onClick={() => setShowHelpModal(true)} className={titleButtonClass}><HelpCircle size={16} strokeWidth={1.75} /></button></Tooltip>
            </>)}
            {rightSidebarAllowed && <>
              {!narrowScreen && <span aria-hidden="true" className="mx-1 h-4 w-px bg-deepseek-border" />}
              <RightSidebarToggle expanded={rightSidebar.visible} onToggle={rightSidebar.toggle} shortcutLabel={isMac ? '⌘⌥B' : 'Ctrl+Alt+B'} />
            </>}
          </div>
        }>
          <div className="h-full flex items-center gap-0.5 pr-2" style={{ pointerEvents: 'auto', WebkitAppRegion: 'no-drag', paddingLeft: isMac ? '78px' : '8px' } as React.CSSProperties}>
            <Tooltip content={isSidebarCollapsed ? t('shell.expandSidebar') : t('shell.collapseSidebar')}><button type="button" aria-label={isSidebarCollapsed ? t('shell.expandSidebar') : t('shell.collapseSidebar')} aria-expanded={!isSidebarCollapsed} onClick={() => setIsSidebarCollapsed(!isSidebarCollapsed)} className={`${titleButtonClass} md:p-1.5 p-2`}><IconSidebarToggle size={22} className="dark:invert transition-[filter] duration-200 opacity-80" /></button></Tooltip>
            {!narrowScreen && (<>
              <Tooltip content={t('shell.back')}><button type="button" aria-label={t('shell.back')} disabled={!canGoBack} onClick={handleNavBack} className={titleButtonClass}><ArrowLeft size={16} strokeWidth={1.75} /></button></Tooltip>
              <Tooltip content={t('shell.forward')}><button type="button" aria-label={t('shell.forward')} disabled={!canGoForward} onClick={handleNavForward} className={titleButtonClass}><ArrowRight size={16} strokeWidth={1.75} /></button></Tooltip>
              <span aria-hidden="true" className="mx-1.5 h-4 w-px bg-deepseek-border" />
            </>)}
          </div>
          <div id="desktop-tool-menus" className="flex h-full shrink-0 items-center" />
        </AppTitleBar>
        {narrowScreen && !isSidebarCollapsed && (
          <div className="fixed inset-0 z-40 bg-black/30" aria-hidden="true" onClick={() => setIsSidebarCollapsed(true)} />
        )}
        <Sidebar overlay={narrowScreen} isCollapsed={isSidebarCollapsed} toggleSidebar={() => setIsSidebarCollapsed(!isSidebarCollapsed)} refreshTrigger={refreshTrigger} onNewChatClick={handleNewChat} onOpenSettings={() => { navigate('/settings'); setShowUpgrade(false); }} onCloseOverlays={() => setShowUpgrade(false)} titleBarHeight={titleBarHeight} showHelpModal={showHelpModal} onHelpModalChange={setShowHelpModal} />
        <div className="flex-1 flex flex-col h-full min-w-0 overflow-hidden relative" style={{ paddingTop: `${titleBarHeight}px` }}>
          {isChatMode && !showUpgrade && (location.pathname === '/' || location.pathname.startsWith('/chat/')) && (
            <ChatHeader title={currentChatTitle} showArtifacts={showArtifacts} documentPanelDoc={documentPanelDoc} onOpenArtifacts={handleOpenArtifacts} hasArtifacts={artifacts.length > 0} onTitleRename={handleTitleChange} />
          )}
          <div className="flex-1 flex overflow-hidden relative" ref={contentContainerRef}>
            <div className="flex-1 flex flex-col h-full min-w-0">
              <SearchStartupReminder />
              {showUpgrade ? (
                <UpgradePlan onClose={() => setShowUpgrade(false)} />
              ) : location.pathname === '/settings' ? (
                <SettingsPage onCreateWithDeepSeek={handleCreateSkillWithDeepSeek} />
              ) : location.pathname === '/chats' ? (
                <ChatsPage />
              ) : location.pathname === '/customize' ? (
                <CustomizePage onCreateWithDeepSeek={handleCreateSkillWithDeepSeek} />
              ) : location.pathname === '/projects' ? (
                <ProjectsPage />
              ) : location.pathname === '/artifacts' ? (
                <ArtifactsPage onTryPrompt={(prompt) => {
                  if (prompt === '__remix__') sessionStorage.setItem('artifact_prompt', '__remix__');
                  else sessionStorage.setItem('artifact_prompt', prompt);
                  handleNewChat();
                  window.location.hash = '#/';
                }} />
              ) : location.pathname === '/design' ? (
                <DesignPage />
              ) : location.pathname === '/memory' ? (
                <FileMemoryPanel />
              ) : location.pathname === '/code' ? (
                <CodeWorkspace />
              ) : (
                <MainContent onNewChat={refreshSidebar} resetKey={newChatKey} onOpenDocument={handleOpenDocument} onArtifactsUpdate={handleArtifactsUpdate} onOpenArtifacts={handleOpenArtifacts} onTitleChange={handleTitleChange} onChatModeChange={handleChatModeChange} />
              )}
            </div>
            <RightPanelSlot
              containerRef={contentContainerRef}
              documentPanelDoc={documentPanelDoc}
              documentPanelWidth={documentPanelWidth}
              onDocumentPanelResize={setDocumentPanelWidth}
              onCloseDocument={handleCloseDocument}
              showArtifacts={showArtifacts}
              artifacts={artifacts}
              onCloseArtifacts={handleCloseArtifacts}
              onOpenDocument={handleOpenDocument}
              sidebarVisible={rightSidebar.visible}
              onCloseSidebar={rightSidebar.close}
            />
          </div>
        </div>
      </div>
      {activeAnnouncement && (
        <Modal
          isOpen
          onClose={() => {}}
          closeOnOverlayClick={false}
          showCloseButton={false}
          size="lg"
          layerClassName="z-[120]"
          footer={<>
            <span className="mr-auto text-[12px] text-deepseek-textTertiary">{unreadAnnouncements.length > 1 ? t('shell.announcementMore', { count: unreadAnnouncements.length - 1 }) : t('shell.announcementHint')}</span>
            <button type="button" onClick={handleAnnouncementRead} disabled={isMarkingAnnouncementRead} className="h-9 rounded-md bg-accent px-4 text-[13px] font-medium text-accent-on transition-colors hover:bg-accent-hover disabled:cursor-not-allowed disabled:opacity-50">{isMarkingAnnouncementRead ? t('shell.loading') : t('shell.markRead')}</button>
          </>}
        >
          <div className="flex items-start gap-3 pb-4">
            <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-accent-subtle text-accent-text"><BellRing size={18} /></div>
            <div className="min-w-0">
              <h3 className="break-words text-[16px] font-semibold text-deepseek-text">{activeAnnouncement.title}</h3>
              <p className="mt-0.5 text-[12px] text-deepseek-textTertiary">{t('shell.announcement')} · {activeAnnouncement.created_at?.slice(0, 16).replace('T', ' ') || ''}</p>
            </div>
          </div>
          <div className="max-h-[50vh] overflow-y-auto whitespace-pre-wrap break-words text-[14px] leading-7 text-deepseek-text">{activeAnnouncement.content}</div>
        </Modal>
      )}
      {showCodingView && showAgentPanel && <AgentPanel onClose={() => setShowAgentPanel(false)} />}
      {showAnalyticsPanel && <AnalyticsPanel onClose={() => setShowAnalyticsPanel(false)} />}
    </>
  );
};

const App = () => {
  return (
    <ErrorBoundary>
      <HashRouter>
        <Routes>
          <Route path="/login" element={loginEnabled ? <WindowFrame><Auth /></WindowFrame> : <Navigate to="/" replace />} />
          <Route path="/admin" element={<WindowFrame><AdminLayout /></WindowFrame>}>
            <Route index element={<AdminDashboard />} />
            <Route path="keys" element={<AdminKeyPool />} />
            <Route path="models" element={<AdminModels />} />
            <Route path="users" element={<AdminUsers />} />
            <Route path="announcements" element={<AdminAnnouncements />} />
            <Route path="plans" element={<AdminPlans />} />
            <Route path="redemption" element={<AdminRedemption />} />
          </Route>
          <Route path="/" element={<Layout />} />
          <Route path="/chats" element={<Layout />} />
          <Route path="/customize" element={<Layout />} />
          <Route path="/projects" element={<Layout />} />
          <Route path="/artifacts" element={<Layout />} />
          <Route path="/settings" element={<Layout />} />
          <Route path="/design" element={<Layout />} />
          <Route path="/memory" element={<Layout />} />
          <Route path="/code" element={<Layout />} />
          <Route path="/chat/:id" element={<Layout />} />
          <Route path="*" element={<Navigate to="/" replace />} />
        </Routes>
      </HashRouter>
    </ErrorBoundary>
  );
};

export default App;
