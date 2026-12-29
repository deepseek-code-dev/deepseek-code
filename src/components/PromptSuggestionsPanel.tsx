import React from 'react';
import { ArrowUpLeft, BarChart3, BookOpen, Bug, CalendarRange, FileText, FlaskConical, FolderTree, GitPullRequest, Languages, ListChecks, PenLine, Shuffle } from 'lucide-react';
import { getPromptSuggestions, type SuggestionIcon } from '../data/promptSuggestions';
import { useI18n } from '../hooks/useI18n';

interface PromptSuggestionsPanelProps {
  onSelectPrompt: (prompt: string) => void;
  mode?: 'home' | 'code';
}

const ICONS: Record<SuggestionIcon, React.ComponentType<{ size?: number; strokeWidth?: number }>> = {
  write: PenLine,
  summarize: ListChecks,
  analyze: BarChart3,
  plan: CalendarRange,
  learn: BookOpen,
  translate: Languages,
  explore: FolderTree,
  bug: Bug,
  test: FlaskConical,
  review: GitPullRequest,
  refactor: Shuffle,
  docs: FileText,
};

const PromptSuggestionsPanel: React.FC<PromptSuggestionsPanelProps> = ({ onSelectPrompt, mode = 'home' }) => {
  const { t, language } = useI18n();
  const items = getPromptSuggestions(mode, language);

  return (
    <section aria-label={t('home.suggestions')} className="prompt-suggestions relative z-0 mt-4 grid w-full min-w-0 max-w-full grid-cols-[auto_auto_minmax(0,1fr)] gap-x-3">
      {items.map(item => {
        const Icon = ICONS[item.icon];
        return (
          <button
            key={item.id}
            type="button"
            onClick={() => onSelectPrompt(item.prompt)}
            className="group col-span-3 grid h-10 min-w-0 grid-cols-subgrid items-center rounded-lg px-3 text-left text-[13.5px] transition-colors hover:bg-deepseek-hover"
          >
            <span className="suggestion-icon shrink-0 text-deepseek-textTertiary transition-colors group-hover:text-accent-text"><Icon size={17} strokeWidth={1.75} /></span>
            <span className="suggestion-name font-medium text-deepseek-text">{item.title}</span>
            <span className="suggestion-detail min-w-0 truncate text-deepseek-textTertiary">{item.description}</span>
            <ArrowUpLeft aria-hidden="true" size={15} className="suggestion-insert hidden text-accent-text opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100" />
          </button>
        );
      })}
    </section>
  );
};

export default PromptSuggestionsPanel;
