import React, { useState, useEffect, useMemo, useRef } from 'react';
import { Search, X, MessageSquare } from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { useI18n } from '../hooks/useI18n';

interface Chat {
  id: string;
  title: string;
  updated_at: string;
  created_at: string;
}

interface SearchModalProps {
  isOpen: boolean;
  onClose: () => void;
  chats: Chat[];
}

const getTimeLabel = (dateStr: string, t: (key: string) => string) => {
  const date = new Date(dateStr);
  const now = new Date();
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const yesterday = new Date(today);
  yesterday.setDate(yesterday.getDate() - 1);
  const last7Days = new Date(today);
  last7Days.setDate(last7Days.getDate() - 7);

  if (date >= today) return t('customize.today');
  if (date >= yesterday) return t('customize.yesterday');
  if (date >= last7Days) return t('customize.pastWeek');
  return t('customize.pastMonth');
};

const SearchModal: React.FC<SearchModalProps> = ({ isOpen, onClose, chats }) => {
  const { t } = useI18n();
  const [query, setQuery] = useState('');
  const [active, setActive] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLUListElement>(null);
  const navigate = useNavigate();

  useEffect(() => {
    if (isOpen) {
      const timer = setTimeout(() => inputRef.current?.focus(), 50);
      return () => clearTimeout(timer);
    }
    setQuery('');
  }, [isOpen]);

  const filteredChats = useMemo(() => {
    const lowerQuery = query.trim().toLowerCase();
    if (!lowerQuery) return chats;
    return chats.filter(chat => (chat.title || t('customize.untitledConversation')).toLowerCase().includes(lowerQuery));
  }, [query, chats, t]);

  useEffect(() => { setActive(0); }, [query, isOpen]);
  useEffect(() => {
    listRef.current?.querySelector<HTMLElement>(`[data-index="${active}"]`)?.scrollIntoView?.({ block: 'nearest' });
  }, [active]);

  if (!isOpen) return null;

  const handleSelectChat = (id: string) => {
    navigate(`/chat/${id}`);
    onClose();
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape') { e.preventDefault(); onClose(); return; }
    if (!filteredChats.length) return;
    if (e.key === 'ArrowDown') { e.preventDefault(); setActive(i => (i + 1) % filteredChats.length); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); setActive(i => (i - 1 + filteredChats.length) % filteredChats.length); }
    else if (e.key === 'Enter') { e.preventDefault(); handleSelectChat(filteredChats[Math.min(active, filteredChats.length - 1)].id); }
  };

  const optionId = (index: number) => `search-chat-option-${index}`;

  return (
    <div className="fixed inset-0 z-[100] flex items-start justify-center px-4 pt-[14vh]" onClick={onClose}>
      <div className="absolute inset-0 bg-[var(--bg-overlay)]" />
      <div
        role="dialog"
        aria-modal="true"
        aria-label={t('customize.searchChatsProjects')}
        onKeyDown={onKeyDown}
        onClick={e => e.stopPropagation()}
        className="relative flex max-h-[60vh] w-full max-w-[600px] flex-col overflow-hidden rounded-xl border border-deepseek-border bg-deepseek-input shadow-elev-xl animate-in fade-in zoom-in-95 duration-150"
      >
        <div className="flex items-center gap-3 border-b border-deepseek-border px-4 py-3">
          <Search size={18} className="shrink-0 text-deepseek-textTertiary" />
          <input
            ref={inputRef}
            type="text"
            role="combobox"
            aria-expanded="true"
            aria-controls="search-chat-results"
            aria-activedescendant={filteredChats.length ? optionId(active) : undefined}
            aria-label={t('customize.searchChatsProjects')}
            className="flex-1 border-none bg-transparent text-[15px] text-deepseek-text outline-none focus-visible:outline-none placeholder:text-deepseek-textTertiary"
            placeholder={t('customize.searchChatsProjects')}
            value={query}
            onChange={e => setQuery(e.target.value)}
          />
          <button onClick={onClose} aria-label={t('chatChrome.close')} className="btn-icon">
            <X size={16} />
          </button>
        </div>

        <div className="flex-1 overflow-y-auto py-1.5">
          {filteredChats.length === 0 ? (
            <div className="px-6 py-12 text-center text-[13px] text-deepseek-textSecondary">{t('customize.noResultsSearch')}</div>
          ) : (
            <ul ref={listRef} id="search-chat-results" role="listbox" className="space-y-0.5 px-1.5">
              {filteredChats.map((chat, index) => (
                <li
                  key={chat.id}
                  id={optionId(index)}
                  data-index={index}
                  role="option"
                  aria-selected={index === active}
                  onMouseMove={() => setActive(index)}
                  onClick={() => handleSelectChat(chat.id)}
                  className={`flex cursor-pointer items-center justify-between gap-3 rounded-md px-3 py-2 ${index === active ? 'bg-deepseek-hover' : ''}`}
                >
                  <span className="flex min-w-0 flex-1 items-center gap-3">
                    <MessageSquare size={15} className="shrink-0 text-deepseek-textTertiary" />
                    <span className="truncate text-[14px] text-deepseek-text">{chat.title || t('customize.untitledConversation')}</span>
                  </span>
                  <span className="shrink-0 text-[12px] text-deepseek-textTertiary">{getTimeLabel(chat.updated_at || chat.created_at, t)}</span>
                </li>
              ))}
            </ul>
          )}
        </div>
        <div className="border-t border-deepseek-border px-4 py-2 text-[11px] text-deepseek-textTertiary">{t('chatChrome.searchHint')}</div>
      </div>
    </div>
  );
};

export default SearchModal;
