import React from 'react';
import { BarChart3, BookOpen, Bug, CalendarRange, FileText, FlaskConical, FolderTree, GitPullRequest, Languages, ListChecks, PenLine, Shuffle } from 'lucide-react';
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
    <section aria-label={t('home.suggestions')} className="relative z-0 w-full min-w-0 max-w-full mt-8">
      <h2 className="section-label mb-3 px-1">{t('home.suggestions')}</h2>
      <div className="grid w-full min-w-0 grid-cols-1 gap-2.5 sm:grid-cols-2 lg:grid-cols-3">
        {items.map(item => {
          const Icon = ICONS[item.icon];
          return (
            <button
              key={item.id}
              type="button"
              onClick={() => onSelectPrompt(item.prompt)}
              className="group flex min-w-0 items-start gap-3 rounded-lg border border-deepseek-border bg-deepseek-input px-3.5 py-3 text-left transition-[border-color,box-shadow,background-color] duration-150 hover:border-deepseek-borderStrong hover:shadow-xs"
            >
              <span className="mt-0.5 flex h-7 w-7 shrink-0 items-center justify-center rounded-md bg-accent-subtle text-accent-text transition-colors group-hover:bg-accent-subtle-hover">
                <Icon size={15} strokeWidth={1.75} />
              </span>
              <span className="min-w-0">
                <span className="block truncate text-[13px] font-medium text-deepseek-text">{item.title}</span>
                <span className="mt-0.5 block line-clamp-2 text-[12px] leading-[17px] text-deepseek-textSecondary">{item.description}</span>
              </span>
            </button>
          );
        })}
      </div>
    </section>
  );
};

export default PromptSuggestionsPanel;
