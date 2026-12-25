import { useI18n } from '../../hooks/useI18n';
import FileChangeView, { observedChangesOf } from './FileChangeView';
import { commandStreams, rawText, toolCategory, gitAddContent } from './model';
import { builtinToolText } from './toolText';

export default function ToolOutput({ name, result, empty: emptyProp, showLabels = true }: { name: string; result: unknown; empty?: string; showLabels?: boolean }) {
  const { t } = useI18n();
  const empty = emptyProp ?? t('toolPanel.noOutput');
  const streams = toolCategory(name) === 'Ran commands' ? commandStreams(result) : null;
  const preClass = 'max-h-[400px] overflow-auto font-mono text-xs leading-relaxed';
  const text = builtinToolText(name, result);
  const git = gitAddContent(name, result);
  if (git !== null) return <pre className={`${preClass} whitespace-pre-wrap break-words`}>{git}</pre>;
  if (text !== null) return <pre className={`${preClass} whitespace-pre-wrap break-words`}>{text || empty}</pre>;
  if (!streams) return <pre className={`${preClass} whitespace-pre-wrap break-words`}>{rawText(result) || empty}</pre>;
  const changes = observedChangesOf(result);
  if (!streams.stdout && !streams.stderr && !changes.length) return <pre className={`${preClass} whitespace-pre`}>{empty}</pre>;
  return <div className="space-y-3">
    {streams.stdout && <section aria-label="stdout">{showLabels && <div className="mb-1 text-xs text-deepseek-textSecondary">stdout</div>}<pre className={`${preClass} whitespace-pre`}>{streams.stdout}</pre></section>}
    {streams.stderr && <section aria-label="stderr">{showLabels && <div className="mb-1 text-xs text-red-500">stderr</div>}<pre className={`${preClass} whitespace-pre text-red-500`}>{streams.stderr}</pre></section>}
    {/* A file without rows was created, deleted, or is too long to show. */}
    {changes.map(change => change.rows?.length
      ? <FileChangeView key={change.path} change={change} />
      : <div key={change.path} className="flex gap-3 font-mono text-xs"><span className="min-w-0 truncate" title={change.path}>{change.path}</span>
        {!!change.added && <span className="text-success">+{change.added}</span>}{!!change.removed && <span className="text-danger">−{change.removed}</span>}</div>)}
  </div>;
}
