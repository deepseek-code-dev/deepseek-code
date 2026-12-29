import { Activity, Folder, MessagesSquare, Settings, SquarePen } from 'lucide-react';
import { useLocation, useNavigate } from 'react-router-dom';
import { useI18n } from '../hooks/useI18n';
import { useProjectStore } from '../stores/useProjectStore';
import { useStreamingStore } from '../stores/useStreamingStore';

export default function PhoneNavigation({ onNewChat }: { onNewChat: () => void }) {
  const { t } = useI18n();
  const { pathname, search } = useLocation();
  const navigate = useNavigate();
  const count = useStreamingStore(s => s.streamingIds.size);
  const chat = pathname.startsWith('/chat/');
  const running = pathname === '/chats' && new URLSearchParams(search).get('running') === '1';
  if (!chat && !['/', '/chats', '/projects', '/settings'].includes(pathname)) return null;
  const items = [
    { icon: MessagesSquare, label: t('sidebar.chats'), path: '/chats', active: chat || (pathname === '/chats' && !running) },
    { icon: Folder, label: t('sidebar.projects'), path: '/projects', active: pathname === '/projects' },
    { icon: SquarePen, label: t('sidebar.newChat'), path: '/', active: pathname === '/' },
    { icon: Activity, label: t('sidebar.running'), path: '/chats?running=1', active: running, count },
    { icon: Settings, label: t('sidebar.settings'), path: '/settings', active: pathname === '/settings' },
  ];
  return <nav aria-label={t('sidebar.mainNavigation')} className="phone-navigation grid shrink-0 grid-cols-5 border-t border-deepseek-border bg-deepseek-bg px-1">
    {items.map(({ icon: Icon, label, path, active, count }) => (
      <button type="button" key={path} title={label} aria-current={active ? 'page' : undefined}
        className={`flex min-w-0 flex-col items-center gap-1 rounded-md py-1.5 text-[11px] font-medium ${active ? 'text-accent-text' : 'text-deepseek-textSecondary'}`}
        onClick={() => {
          if (path !== '/') return navigate(path);
          const { currentProjectId, pendingProjectId } = useProjectStore.getState();
          const projectId = chat ? currentProjectId : pendingProjectId;
          onNewChat();
          navigate('/', { state: projectId ? { createdProjectId: projectId } : null });
        }}>
        <span className="relative"><Icon size={20} strokeWidth={active ? 2.2 : 1.75} />
          {!!count && <span className="absolute -right-3 -top-1 rounded-full bg-accent px-1 text-[10px] text-accent-on">{count}</span>}
        </span>
        <span className="max-w-full truncate">{label}</span>
      </button>
    ))}
  </nav>;
}
