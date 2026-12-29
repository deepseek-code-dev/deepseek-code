import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ChevronDown, Folder, Search, Wrench, SquarePen, Terminal, Cpu, Eye, Code, Palette, Sparkles, Brain, Users, Globe, GitBranch, Github, BookOpen, LayoutGrid } from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { useI18n } from '../hooks/useI18n';
import { useGeneralSettingsStore } from '../stores/useGeneralSettingsStore';
import { useUIStore } from '../stores/useUIStore';
import { hasNativeDesktop } from '../services/bridgeConnection';

const isMacPlatform = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent);
export const SEARCH_SHORTCUT_LABEL = isMacPlatform ? '⌘K' : 'Ctrl K';

export type SidebarPanel = 'browser' | 'terminal' | 'agent' | 'worktrees' | 'preview' | 'knowledge' | 'github' | 'appstudio';

export default function SidebarNavigation({ collapsed, onNewChat, onSearch, onPanel, onNavigate, onSwarm }: {
  collapsed: boolean; onNewChat: () => void; onSearch: () => void;
  onPanel: (panel: SidebarPanel) => void; onNavigate: (label: string) => void; onSwarm: () => void;
}) {
  const navigate = useNavigate();
  const { t } = useI18n();
  const showCodingView = useGeneralSettingsStore(state => state.showCodingView);
  // Tools that cannot work here are left out: a phone cannot start programs such
  // as a shell or git, and two panels only have commands in the Desktop app.
  const subprocess = useUIStore(state => state.subprocess);
  const desktop = hasNativeDesktop();
  const [position, setPosition] = useState<{ left: number; top: number } | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!position) return;
    const outside = (event: Event) => {
      if (!menuRef.current?.contains(event.target as Node) && !triggerRef.current?.contains(event.target as Node)) setPosition(null);
    };
    menuRef.current?.querySelector<HTMLButtonElement>('button')?.focus();
    const key = (event: KeyboardEvent) => {
      if (event.key === 'Escape') { setPosition(null); triggerRef.current?.focus(); }
    };
    const resize = () => setPosition(null);
    document.addEventListener('mousedown', outside);
    document.addEventListener('focusin', outside);
    window.addEventListener('keydown', key);
    window.addEventListener('resize', resize);
    return () => {
      document.removeEventListener('mousedown', outside);
      document.removeEventListener('focusin', outside);
      window.removeEventListener('keydown', key);
      window.removeEventListener('resize', resize);
    };
  }, [position]);
  const groups = [
    [
      ...(subprocess ? [{ label: t('sidebar.terminal'), icon: Terminal, action: () => onPanel('terminal') }] : []),
      { label: t('sidebar.browser'), icon: Globe, action: () => onPanel('browser') },
      { label: t('sidebar.preview'), icon: Eye, action: () => onPanel('preview') },
      { label: t('sidebar.code'), icon: Code, action: () => onNavigate('Code') },
      ...(desktop ? [{ label: 'GitHub', icon: Github, action: () => onPanel('github') }] : []),
    ],
    [
      ...(showCodingView ? [
        { label: t('sidebar.agent'), icon: Cpu, action: () => onPanel('agent') },
        ...(subprocess ? [{ label: t('shell.agentWorktree'), icon: GitBranch, action: () => onPanel('worktrees') }] : []),
      ] : []),
      { label: t('sidebar.swarmCollaboration'), icon: Users, action: onSwarm },
    ],
    [
      { label: t('sidebar.design'), icon: Palette, action: () => onNavigate('Design') },
      { label: t('sidebar.artifacts'), icon: Sparkles, action: () => onNavigate('Artifacts') },
      { label: t('sidebar.memory'), icon: Brain, action: () => onNavigate('Memory') },
      { label: t('sidebar.knowledge'), icon: BookOpen, action: () => onPanel('knowledge') },
      ...(desktop ? [{ label: t('sidebar.appStudio'), icon: LayoutGrid, action: () => onPanel('appstudio') }] : []),
    ],
  ];
  const rowClass = `flex h-8 w-full items-center gap-2.5 rounded-md text-left text-[13px] text-deepseek-navActive transition-colors hover:bg-deepseek-hover hover:text-deepseek-text ${collapsed ? 'justify-center px-0' : 'px-2'}`;
  const menuItemClass = 'flex h-8 w-full items-center gap-2.5 rounded-md px-2 text-left text-[13px] text-deepseek-text transition-colors hover:bg-deepseek-hover focus-visible:bg-deepseek-hover focus-visible:outline-none';
  return <nav aria-label={t('sidebar.mainNavigation')} className="sidebar-actions space-y-0.5 mb-2">
    <button type="button" aria-label={t('sidebar.newChat')} title={collapsed ? t('sidebar.newChat') : undefined} onClick={onNewChat} className={`sidebar-new-chat ${rowClass}`}>
      <SquarePen size={16} className="shrink-0" />{!collapsed && t('sidebar.newChat')}
    </button>
    <button type="button" aria-label={t('sidebar.search')} title={collapsed ? `${t('sidebar.search')} (${SEARCH_SHORTCUT_LABEL})` : undefined} onClick={onSearch} className={rowClass}>
      <Search size={16} className="shrink-0" />
      {!collapsed && <><span className="flex-1">{t('sidebar.search')}</span><kbd className="kbd">{SEARCH_SHORTCUT_LABEL}</kbd></>}
    </button>
    <button ref={triggerRef} type="button" aria-label={t('sidebar.tools')} title={collapsed ? t('sidebar.tools') : undefined} aria-haspopup="menu" aria-expanded={!!position}
      className={`${rowClass} ${position ? 'bg-deepseek-hover' : ''}`}
      onClick={event => {
        const rect = event.currentTarget.getBoundingClientRect();
        setPosition(position ? null : { left: Math.max(8, Math.min(rect.left, window.innerWidth - 232)), top: rect.bottom + 4 });
      }}>
      <Wrench size={16} className="shrink-0" />
      {!collapsed && <><span className="flex-1">{t('sidebar.tools')}</span><ChevronDown size={13} className={position ? 'rotate-180' : ''} /></>}
    </button>
    {position && createPortal(<div ref={menuRef} role="menu" aria-label={t('sidebar.tools')} style={{ ...position, maxHeight: window.innerHeight - position.top - 8 }}
      onKeyDown={event => {
        if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
        event.preventDefault();
        const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('button'));
        const current = buttons.indexOf(document.activeElement as HTMLButtonElement);
        const index = event.key === 'Home' ? 0 : event.key === 'End' ? buttons.length - 1 : (current + (event.key === 'ArrowDown' ? 1 : buttons.length - 1)) % buttons.length;
        buttons[index]?.focus();
      }} className="fixed z-[10010] w-56 overflow-y-auto rounded-lg border border-deepseek-border bg-deepseek-input px-1 shadow-elev-lg animate-fade-in">
      {groups.map((items, index) => <div key={index} className="border-deepseek-border py-1 [&+div]:border-t">
        {items.map(item => <button type="button" role="menuitem" key={item.label} onClick={() => { item.action(); setPosition(null); }} className={menuItemClass}><item.icon size={15} className="shrink-0 text-deepseek-textSecondary" />{item.label}</button>)}
      </div>)}
    </div>, document.body)}
    {collapsed && <button type="button" aria-label={t('sidebar.projects')} title={t('sidebar.projects')} onClick={() => navigate('/projects')} className={rowClass}><Folder size={16} /></button>}
  </nav>;
}
