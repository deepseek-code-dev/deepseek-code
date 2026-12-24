import { PanelRight, PanelRightClose } from 'lucide-react';
import Tooltip from '../../components/ui/Tooltip';
import { useI18n } from '../../hooks/useI18n';
import { RIGHT_SIDEBAR_ID } from './RightSidebar';

export default function RightSidebarToggle({ expanded, onToggle, large = false, shortcutLabel = 'Ctrl+Alt+B' }: {
  expanded: boolean;
  onToggle: () => void;
  /** A touch-sized button for phones. */
  large?: boolean;
  shortcutLabel?: string;
}) {
  const { t } = useI18n();
  const Icon = expanded ? PanelRightClose : PanelRight;
  return (
    <Tooltip content={`${t(expanded ? 'rightSidebar.hide' : 'rightSidebar.show')} (${shortcutLabel})`} position="bottom">
      <button
        type="button"
        aria-label={t('rightSidebar.toggle')}
        aria-expanded={expanded}
        aria-controls={expanded ? RIGHT_SIDEBAR_ID : undefined}
        aria-keyshortcuts={shortcutLabel.startsWith('Ctrl') ? 'Control+Alt+B' : 'Meta+Alt+B'}
        onClick={onToggle}
        className={`flex items-center justify-center ${large ? 'h-11 w-11' : 'p-1.5'} rounded-md transition-colors hover:bg-black/5 dark:hover:bg-white/5 ${expanded ? 'text-deepseek-text' : 'text-deepseek-textSecondary hover:text-deepseek-text'}`}
      >
        <Icon size={large ? 20 : 16} strokeWidth={1.5} />
      </button>
    </Tooltip>
  );
}
