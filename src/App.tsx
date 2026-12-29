import React, { useState, useEffect, useCallback, useRef } from 'react';
import { loginEnabled } from './utils/login';
import { pageBefore, settingsParent } from './utils/pageBefore';
import { HashRouter, Routes, Route, Navigate, useLocation, useNavigate } from 'react-router-dom';
import { BellRing, ArrowLeft, ArrowRight, ZoomIn, PanelLeft } from 'lucide-react';
import Modal from './components/ui/Modal';
import Sidebar, { SIDEBAR_COLLAPSED_WIDTH } from './components/Sidebar';
import AppTitleBar, { hasCustomTitleBar, hasMacTitleBar, WindowDragRegion, WindowFrame } from './components/AppTitleBar';
import MainContent from './components/MainContent';
import { IconSidebarToggle } from './components/Icons';
import { updateConversation, deleteConversation, exportConversation, getUnreadAnnouncements, markAnnouncementRead, getSystemStatus, detectBridgePort } from './api';
import GitBashRequiredModal from './components/GitBashRequiredModal';
import Auth from './components/Auth';
import SettingsPage from './components/SettingsPage';
import SearchStartupReminder from './components/SearchStartupReminder';
import AgentPanel from './components/AgentPanel';
import { leaveHiddenHome, useGeneralSettingsStore } from './stores/useGeneralSettingsStore';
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
import PhoneNavigation from './components/PhoneNavigation';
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
import { TitleBarSlot } from './components/PageTitle';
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
      if (!cancelled) useUIStore.getState().setSubprocess(status.subprocess !== false);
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

  const isMac = hasMacTitleBar();
  useEffect(() => {
    if (tauriAPI.isTauri) {
      tauriAPI.showMainWindow();
    }
  }, []);

  const location = useLocation();
  const navigate = useNavigate();
  // On phones the sidebar is an overlay drawer: start closed and close it after navigating.
  const narrowScreen = useNarrowScreen();
  useEffect(() => {
    if (narrowScreen) setIsSidebarCollapsed(true);
  }, [narrowScreen, location.key, setIsSidebarCollapsed]);

  const showHome = useGeneralSettingsStore(s => s.showHome);
  useEffect(() => { leaveHiddenHome(location.pathname); }, [showHome, location.pathname]);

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

  const goBackTo = (newIndex: number) => {
    isNavAction.current = true;
    setNavIndex(newIndex);
    navigate(navHistory[newIndex]);
  };
  const handleNavBack = () => {
    if (canGoBack) goBackTo(navIndex - 1);
  };

  // Phones have no page list beside the page: go up inside the settings, then to the page before this one, or home.
  const leavePage = () => {
    const parent = settingsParent(location.pathname, location.search);
    if (parent) return navigate(parent);
    const previous = pageBefore(navHistory, navIndex);
    if (previous >= 0) goBackTo(previous);
    else navigate('/');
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
  const [titleSlot, setTitleSlot] = useState<HTMLDivElement | null>(null);
  const [tabHost, setTabHost] = useState<HTMLDivElement | null>(null);
  const rightSidebar = useRightSidebarController({
    allowed: rightSidebarAllowed,
    pathname: location.pathname,
    narrowScreen,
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

  const titleButtonClass = `${narrowScreen ? 'h-11 w-11' : 'p-1.5'} ` + 'flex items-center justify-center rounded-md text-deepseek-textSecondary transition-colors hover:bg-deepseek-hover hover:text-deepseek-text disabled:pointer-events-none disabled:text-deepseek-navDisabled';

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

  const sidebarHeader = !narrowScreen && !isSidebarCollapsed;
  const showTabs = rightSidebar.visible && !narrowScreen;
  const windowControls = hasCustomTitleBar() ? 3 * 46 : 0;
  // Native traffic lights don't scale with CSS zoom. The collapsed rail covers part of their inset.
  const railWidth = !narrowScreen && isSidebarCollapsed ? SIDEBAR_COLLAPSED_WIDTH : 0;
  const navigation = (
    <div dir="ltr" className="flex h-11 shrink-0 items-center gap-1 pr-2" style={{ paddingLeft: isMac ? Math.max(8, 84 / zoomLevel - railWidth) : 8 }}>
      <Tooltip position="bottom" content={isSidebarCollapsed ? t('shell.expandSidebar') : t('shell.collapseSidebar')}>
        <button type="button" aria-label={isSidebarCollapsed ? t('shell.expandSidebar') : t('shell.collapseSidebar')} aria-expanded={!isSidebarCollapsed} onClick={() => setIsSidebarCollapsed(!isSidebarCollapsed)} className={titleButtonClass}>{narrowScreen ? <PanelLeft size={20} strokeWidth={1.5} /> : <IconSidebarToggle size={20} className="dark:invert opacity-80" />}</button>
      </Tooltip>
      {narrowScreen && !/^\/($|chat\/)/.test(location.pathname) && (
        <button type="button" aria-label={t('shell.back')} onClick={leavePage} className={titleButtonClass}><ArrowLeft size={20} strokeWidth={1.75} /></button>
      )}
      {!narrowScreen && <>
        {sidebarHeader && <>
          {!isMac && <span className="pointer-events-none select-none truncate pl-1 text-[14px] font-semibold tracking-tight text-deepseek-text">DeepSeek Code</span>}
          <WindowDragRegion />
        </>}
        <Tooltip position="bottom" content={t('shell.back')}><button type="button" aria-label={t('shell.back')} disabled={!canGoBack} onClick={handleNavBack} className={titleButtonClass}><ArrowLeft size={16} strokeWidth={1.75} /></button></Tooltip>
        <Tooltip position="bottom" content={t('shell.forward')}><button type="button" aria-label={t('shell.forward')} disabled={!canGoForward} onClick={handleNavForward} className={titleButtonClass}><ArrowRight size={16} strokeWidth={1.75} /></button></Tooltip>
      </>}
    </div>
  );

  return (
    <>
      <div className={`safe-area relative flex w-full h-dvh overflow-hidden font-sans antialiased ${narrowScreen ? 'bg-deepseek-bg' : 'desktop-shell bg-deepseek-sidebar'}`} style={{ zoom: zoomLevel }}>
        {showZoomIndicator && (
          <div role="status" className="fixed bottom-6 left-1/2 -translate-x-1/2 z-[300] flex items-center gap-2 rounded-lg bg-deepseek-tooltipBg px-3 py-2 text-[13px] font-medium tabular-nums text-deepseek-tooltipText shadow-elev-lg animate-fade-in">
            <ZoomIn size={14} />
            {Math.round(zoomLevel * 100)}%
            <button type="button" onClick={() => { setZoomLevel(1); localStorage.setItem('app_zoom', '1'); }} className="ml-1 rounded-xs px-1.5 py-0.5 text-[11px] bg-white/15 hover:bg-white/25 dark:bg-black/10 dark:hover:bg-black/20 transition-colors">{t('shell.zoomReset')}</button>
          </div>
        )}
        {narrowScreen && !isSidebarCollapsed && (
          <div className="fixed inset-0 z-50 bg-black/30" aria-hidden="true" onClick={() => setIsSidebarCollapsed(true)} />
        )}
        <Sidebar header={sidebarHeader ? navigation : null} overlay={narrowScreen} isCollapsed={isSidebarCollapsed} toggleSidebar={() => setIsSidebarCollapsed(!isSidebarCollapsed)} refreshTrigger={refreshTrigger} onNewChatClick={handleNewChat} onOpenSettings={() => { navigate('/settings'); setShowUpgrade(false); }} onCloseOverlays={() => setShowUpgrade(false)} />
        <div className="flex-1 flex flex-col h-full min-w-0 overflow-hidden relative [--right-panel-limit:max(280px,100%_-_300px)]">
          <AppTitleBar
            workspace={rightSidebar.fullView ? false : isChatMode && rightSidebarAllowed ? (
              <ChatHeader title={currentChatTitle} showArtifacts={showArtifacts} documentPanelDoc={documentPanelDoc} onOpenArtifacts={handleOpenArtifacts} hasArtifacts={artifacts.length > 0} onTitleRename={handleTitleChange} />
            ) : null}
            trailing={rightSidebarAllowed && <div
              className={`flex h-11 min-w-0 items-center pr-2 ${rightSidebar.fullView ? 'flex-1' : 'shrink-0'} `}
              style={showTabs && !rightSidebar.fullView ? { width: rightSidebar.width - windowControls, maxWidth: `calc(var(--right-panel-limit) - ${windowControls}px)` } : undefined}
            >
              {showTabs && <div ref={setTabHost} className="min-w-0 flex-1" />}
              <RightSidebarToggle large={narrowScreen} expanded={rightSidebar.visible} onToggle={rightSidebar.toggle} shortcutLabel={isMac ? '⌘⌥B' : 'Ctrl+Alt+B'} />
            </div>}
          >
            {!sidebarHeader && navigation}
            {narrowScreen && !(isChatMode && rightSidebarAllowed) && <div ref={setTitleSlot} className="pointer-events-none absolute inset-x-24 top-0 flex h-11 items-center justify-center gap-2" />}
          </AppTitleBar>
          <div className={`flex-1 flex overflow-hidden relative bg-deepseek-bg border-deepseek-border ${narrowScreen ? '' : 'mb-2 mr-2 rounded-2xl border shadow-sm'}`} ref={contentContainerRef}>
            <div className={`flex-1 flex-col h-full min-w-0 ${rightSidebar.fullView ? 'hidden' : 'flex'}`}><TitleBarSlot.Provider value={titleSlot}>
              <SearchStartupReminder />
              {showUpgrade ? (
                <UpgradePlan onClose={() => setShowUpgrade(false)} />
              ) : location.pathname === '/settings' ? (
                <SettingsPage onCreateWithDeepSeek={handleCreateSkillWithDeepSeek} />
              ) : location.pathname === '/chats' ? (
                <ChatsPage key={location.search} />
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
            </TitleBarSlot.Provider></div>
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
              sidebarWidth={rightSidebar.width}
              tabHost={showTabs ? tabHost : null}
              fullView={rightSidebar.fullView}
              onToggleFullView={rightSidebar.toggleFullView}
              onCloseSidebar={rightSidebar.close}
            />
          </div>
          {narrowScreen && !showUpgrade && !rightSidebar.visible && !showArtifacts && !documentPanelDoc && <PhoneNavigation onNewChat={handleNewChat} />}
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
