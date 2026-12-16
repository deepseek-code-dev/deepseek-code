import { useId, useState } from 'react';
import { AlertTriangle, ChevronDown } from 'lucide-react';
import CopyButton from '../../features/trajectory/CopyButton';
import { useI18n } from '../../hooks/useI18n';
import type { RequestErrorDetails } from '../../utils/chatErrors';

export default function RequestErrorCard({ error }: { error: RequestErrorDetails }) {
  const [expanded, setExpanded] = useState(false);
  const { t } = useI18n();
  const detailsId = useId();
  return <div role="alert" className="my-3 w-full max-w-[560px] overflow-hidden rounded-xl border border-deepseek-border bg-deepseek-bg font-sans text-sm text-deepseek-text">
    <div className="flex flex-wrap items-center gap-2 bg-deepseek-hover px-3 py-2.5">
      <AlertTriangle size={15} aria-hidden="true" className="shrink-0 text-red-500" />
      <span className="font-medium">{t('chat.requestFailed')}</span>
      <span className="text-xs text-deepseek-textSecondary">HTTP {error.status}</span>
      <button type="button" aria-expanded={expanded} aria-controls={detailsId} onClick={() => setExpanded(!expanded)} className="ml-auto flex items-center gap-1.5 rounded text-xs hover:text-deepseek-textSecondary focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-4">
        {t(expanded ? 'chatChrome.showLess' : 'chatChrome.showMore')}<ChevronDown size={14} aria-hidden="true" className={`transition-transform ${expanded ? 'rotate-180' : ''}`} />
      </button>
    </div>
    {expanded && <div id={detailsId} className="border-t border-deepseek-border p-3">
      <div className="rounded-lg bg-deepseek-hover p-3">
        <div className="flex items-start gap-2">
          <pre className="min-w-0 flex-1 whitespace-pre-wrap break-words font-mono text-xs leading-relaxed [overflow-wrap:anywhere]">{error.detail}</pre>
          <CopyButton text={`${error.detail}\nStatus: ${error.status}`} label={t('chat.copy')} />
        </div>
      </div>
    </div>}
  </div>;
}
