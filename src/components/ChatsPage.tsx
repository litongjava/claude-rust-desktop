import React, { useState, useEffect, useRef } from 'react';
import { useNavigate } from 'react-router-dom';
import { createPortal } from 'react-dom';
import { Search, Plus, MoreHorizontal, Pencil, Trash2, X, Minus, Check, FolderInput, MessageSquare } from 'lucide-react';
import { getConversations, deleteConversation, updateConversation, getProjects, Project } from '../api';
import { useWorkspaceModeStore, conversationWorkspaceMode } from '../stores/useWorkspaceModeStore';
import { useI18n } from '../hooks/useI18n';
import Modal from './ui/Modal';

const secondaryButton = 'h-9 rounded-md border border-deepseek-border bg-deepseek-input px-3.5 text-[13px] font-medium text-deepseek-text transition-colors hover:bg-deepseek-hover';
const primaryButton = 'h-9 rounded-md bg-accent px-3.5 text-[13px] font-medium text-accent-on transition-colors hover:bg-accent-hover disabled:opacity-50';
const dangerButton = 'h-9 rounded-md bg-danger px-3.5 text-[13px] font-medium text-white transition-opacity hover:opacity-90';

/** Relative time in the interface language, falling back to a date after a week. */
export function formatRelativeTime(dateStr: string, locale: string, now = Date.now()): string {
  if (!dateStr) return '';
  const time = new Date(dateStr).getTime();
  if (Number.isNaN(time)) return '';
  const seconds = Math.round((time - now) / 1000);
  const format = new Intl.RelativeTimeFormat(locale, { numeric: 'auto' });
  const abs = Math.abs(seconds);
  if (abs < 60) return format.format(0, 'second');
  if (abs < 3600) return format.format(Math.round(seconds / 60), 'minute');
  if (abs < 86400) return format.format(Math.round(seconds / 3600), 'hour');
  if (abs < 604800) return format.format(Math.round(seconds / 86400), 'day');
  return new Date(time).toLocaleDateString(locale);
}

function Checkbox({ state }: { state: 'on' | 'off' | 'mixed' }) {
  return state === 'off'
    ? <span className="block h-4 w-4 rounded-xs border border-deepseek-borderStrong bg-deepseek-input" />
    : <span className="flex h-4 w-4 items-center justify-center rounded-xs bg-accent text-accent-on">{state === 'on' ? <Check size={12} strokeWidth={3} /> : <Minus size={12} strokeWidth={3} />}</span>;
}

const ChatsPage = () => {
  const { t, locale } = useI18n();
  const workspaceMode = useWorkspaceModeStore(s => s.mode);
  const navigate = useNavigate();
  const [chats, setChats] = useState<any[]>([]);
  const [searchQuery, setSearchQuery] = useState('');
  const [loading, setLoading] = useState(true);
  const [notice, setNotice] = useState('');
  const [activeMenuId, setActiveMenuId] = useState<string | null>(null);
  const [menuPosition, setMenuPosition] = useState<{ top: number; left: number } | null>(null);
  const [renameChat, setRenameChat] = useState<{ id: string; title: string } | null>(null);
  const [deleteIds, setDeleteIds] = useState<string[] | null>(null);
  const [isSelectionMode, setIsSelectionMode] = useState(false);
  const [selectedChatIds, setSelectedChatIds] = useState<Set<string>>(new Set());
  const [showProjectPicker, setShowProjectPicker] = useState(false);
  const [projectList, setProjectList] = useState<Project[]>([]);
  const [pickerPos, setPickerPos] = useState<{ top: number; left: number } | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const projectBtnRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    setSelectedChatIds(new Set());
    setIsSelectionMode(false);
    setActiveMenuId(null);
    setShowProjectPicker(false);
  }, [workspaceMode]);

  const fetchChats = async () => {
    try {
      const data = await getConversations();
      if (Array.isArray(data)) setChats(data);
    } catch (e) {
      console.error('Failed to fetch chats', e);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    fetchChats();
    const handleClickOutside = (event: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(event.target as Node)) setActiveMenuId(null);
    };
    document.addEventListener('mousedown', handleClickOutside);
    return () => document.removeEventListener('mousedown', handleClickOutside);
  }, []);

  const handleMenuClick = (e: React.MouseEvent, chat: any) => {
    e.stopPropagation();
    const rect = e.currentTarget.getBoundingClientRect();
    setMenuPosition({ top: rect.bottom + 4, left: rect.right - 180 });
    setActiveMenuId(chat.id);
  };

  const confirmDelete = async () => {
    if (!deleteIds) return;
    const ids = new Set(deleteIds);
    try {
      await Promise.all(deleteIds.map(id => deleteConversation(id)));
      setChats(prev => prev.filter(c => !ids.has(c.id)));
      setSelectedChatIds(new Set());
      setIsSelectionMode(false);
    } catch (err) {
      console.error('Failed to delete chats:', err);
      fetchChats();
    }
    setDeleteIds(null);
  };

  const handleRenameSubmit = async () => {
    if (!renameChat || !renameChat.title.trim()) return;
    const { id } = renameChat;
    const title = renameChat.title.trim();
    setRenameChat(null);
    try {
      setChats(prev => prev.map(c => c.id === id ? { ...c, title } : c));
      await updateConversation(id, { title });
    } catch (err) {
      console.error('Failed to rename chat:', err);
      fetchChats();
    }
  };

  const toggleSelectionMode = () => {
    setIsSelectionMode(!isSelectionMode);
    setSelectedChatIds(new Set());
    setNotice('');
  };

  const toggleChatSelection = (id: string) => {
    const next = new Set(selectedChatIds);
    if (next.has(id)) next.delete(id); else next.add(id);
    setSelectedChatIds(next);
  };

  const modeChats = chats.filter(chat => (conversationWorkspaceMode(chat) === 'code') === (workspaceMode === 'code'));
  const filteredChats = modeChats.filter(chat =>
    (chat.title || t('chatsPage.untitled')).toLowerCase().includes(searchQuery.toLowerCase())
  );

  const handleSelectAll = () => {
    setSelectedChatIds(selectedChatIds.size === filteredChats.length ? new Set() : new Set(filteredChats.map(c => c.id)));
  };

  const handleAddToProject = async () => {
    if (selectedChatIds.size === 0) return;
    try {
      const projects = await getProjects();
      if (projects.length === 0) { setNotice(t('chatsPage.noProjects')); return; }
      setProjectList(projects);
      if (projectBtnRef.current) {
        const rect = projectBtnRef.current.getBoundingClientRect();
        setPickerPos({ top: rect.bottom + 6, left: rect.left });
      }
      setShowProjectPicker(true);
    } catch (err) {
      console.error('Failed to load projects:', err);
    }
  };

  const handleMoveToProject = async (projectId: string) => {
    try {
      await Promise.all(Array.from(selectedChatIds).map(id => updateConversation(id, { project_id: projectId })));
      // Moved chats now belong to the project, not this list.
      setChats(prev => prev.filter(c => !selectedChatIds.has(c.id)));
      setSelectedChatIds(new Set());
      setIsSelectionMode(false);
      setShowProjectPicker(false);
    } catch (err) {
      console.error('Failed to move chats to project:', err);
    }
  };

  const selectionState = selectedChatIds.size === 0 ? 'off' : selectedChatIds.size === filteredChats.length ? 'on' : 'mixed';
  const menuChat = chats.find(c => c.id === activeMenuId);

  return (
    <div className="flex-1 h-full bg-deepseek-bg overflow-y-auto">
      <div className="max-w-[800px] mx-auto px-4 py-8 md:px-8 md:py-12">
        <div className="flex items-center justify-between mb-6">
          <h1 className="page-title">{t('chatsPage.title')}</h1>
          <button onClick={() => navigate('/')} className={`${primaryButton} flex items-center gap-1.5`}>
            <Plus size={15} strokeWidth={2.25} />
            {t('chatsPage.newChat')}
          </button>
        </div>

        <div className="relative mb-4">
          <Search size={16} className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-deepseek-textTertiary" />
          <input
            type="search"
            aria-label={t('chatsPage.search')}
            placeholder={t('chatsPage.search')}
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            className="field-control h-10 pl-9 text-[14px]"
          />
        </div>

        {isSelectionMode ? (
          <div className="mb-2 flex h-9 items-center justify-between animate-fade-in">
            <div className="flex items-center gap-3">
              <button onClick={handleSelectAll} aria-label={t('chatsPage.selectAll')} className="flex h-7 w-7 items-center justify-center rounded-md hover:bg-deepseek-hover">
                <Checkbox state={selectionState} />
              </button>
              <span className="text-[13px] text-deepseek-textSecondary">{t('chatsPage.selected', { count: selectedChatIds.size })}</span>
              <div className="ml-1 flex items-center gap-1">
                <button
                  ref={projectBtnRef}
                  disabled={!selectedChatIds.size}
                  className="flex h-8 items-center gap-1.5 rounded-md px-2 text-[13px] text-deepseek-textSecondary transition-colors hover:bg-deepseek-hover hover:text-deepseek-text disabled:opacity-40"
                  onClick={handleAddToProject}
                >
                  <FolderInput size={15} />{t('chatsPage.addToProject')}
                </button>
                <button
                  disabled={!selectedChatIds.size}
                  onClick={() => setDeleteIds(Array.from(selectedChatIds))}
                  className="flex h-8 items-center gap-1.5 rounded-md px-2 text-[13px] text-danger transition-colors hover:bg-danger-subtle disabled:opacity-40"
                >
                  <Trash2 size={15} />{t('chatsPage.deleteSelected')}
                </button>
              </div>
            </div>
            <button onClick={toggleSelectionMode} aria-label={t('chatsPage.exitSelection')} className="rounded-md p-1.5 text-deepseek-textSecondary transition-colors hover:bg-deepseek-hover hover:text-deepseek-text">
              <X size={16} />
            </button>
          </div>
        ) : (
          <div className="mb-2 flex h-9 items-center justify-between text-[13px] text-deepseek-textSecondary">
            <span>{modeChats.length === 1 ? t('chatsPage.countOne') : t('chatsPage.count', { count: modeChats.length })}</span>
            {modeChats.length > 0 && <button onClick={toggleSelectionMode} className="rounded-md px-2 py-1 font-medium text-accent-text hover:bg-accent-subtle">{t('chatsPage.select')}</button>}
          </div>
        )}
        {notice && <div role="status" className="mb-3 rounded-lg border border-deepseek-border bg-deepseek-sidebar px-3 py-2 text-[13px] text-deepseek-textSecondary">{notice}</div>}

        {showProjectPicker && pickerPos && createPortal(
          <>
            <div className="fixed inset-0 z-[90]" onClick={() => setShowProjectPicker(false)} />
            <div role="menu" className="fixed z-[100] w-[240px] rounded-lg border border-deepseek-border bg-deepseek-input py-1 shadow-elev-lg" style={{ top: pickerPos.top, left: pickerPos.left }}>
              <div className="section-label px-3 py-1.5">{t('chatsPage.addToProject')}</div>
              {projectList.map(p => (
                <button key={p.id} role="menuitem" onClick={() => handleMoveToProject(p.id)} className="w-full truncate px-3 py-2 text-left text-[13px] text-deepseek-text transition-colors hover:bg-deepseek-hover">
                  {p.name}
                </button>
              ))}
            </div>
          </>,
          document.body
        )}

        <div className="surface-card overflow-hidden">
          {loading ? (
            <div className="py-10 text-center text-[13px] text-deepseek-textSecondary">{t('chatsPage.loading')}</div>
          ) : filteredChats.length === 0 ? (
            <div className="flex flex-col items-center gap-2 py-12 text-center text-[13px] text-deepseek-textSecondary">
              <MessageSquare size={22} className="text-deepseek-textTertiary" />
              {modeChats.length === 0 ? t('chatsPage.empty') : t('chatsPage.noMatch')}
            </div>
          ) : (
            <ul className="divide-y divide-deepseek-border">
              {filteredChats.map((chat) => {
                const isSelected = selectedChatIds.has(chat.id);
                return (
                  <li
                    key={chat.id}
                    onClick={() => isSelectionMode ? toggleChatSelection(chat.id) : navigate(`/chat/${chat.id}`)}
                    className={`group relative flex cursor-pointer items-center gap-3 px-4 py-3 transition-colors ${isSelected ? 'bg-accent-subtle' : 'hover:bg-deepseek-hover'}`}
                  >
                    <button
                      type="button"
                      aria-label={chat.title || t('chatsPage.untitled')}
                      aria-pressed={isSelected}
                      className={`shrink-0 transition-opacity ${isSelectionMode ? 'opacity-100' : 'w-0 overflow-hidden opacity-0 group-hover:w-auto group-hover:opacity-100'}`}
                      onClick={(e) => {
                        e.stopPropagation();
                        if (!isSelectionMode) setIsSelectionMode(true);
                        toggleChatSelection(chat.id);
                      }}
                    >
                      <Checkbox state={isSelected ? 'on' : 'off'} />
                    </button>
                    <div className="min-w-0 flex-1">
                      <div className="truncate text-[14px] font-medium text-deepseek-text">{chat.title || t('chatsPage.untitled')}</div>
                      <div className="mt-0.5 text-[12px] text-deepseek-textTertiary">
                        {t('chatsPage.updated', { time: formatRelativeTime(chat.updated_at || chat.created_at, locale) })}
                      </div>
                    </div>
                    {!isSelectionMode && (
                      <button
                        aria-label={t('chatsPage.more')}
                        onClick={(e) => handleMenuClick(e, chat)}
                        className={`shrink-0 rounded-md p-1.5 text-deepseek-textSecondary transition-all hover:bg-deepseek-btnHover hover:text-deepseek-text ${activeMenuId === chat.id ? 'opacity-100' : 'opacity-0 group-hover:opacity-100 focus-visible:opacity-100'}`}
                      >
                        <MoreHorizontal size={16} />
                      </button>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      </div>

      {menuChat && menuPosition && !isSelectionMode && (
        <div ref={menuRef} role="menu" className="fixed z-50 flex w-[180px] flex-col rounded-lg border border-deepseek-border bg-deepseek-input py-1 shadow-elev-lg" style={{ top: menuPosition.top, left: menuPosition.left }}>
          <button role="menuitem" onClick={() => { setRenameChat({ id: menuChat.id, title: menuChat.title || '' }); setActiveMenuId(null); }} className="flex items-center gap-2.5 px-3 py-2 text-left text-[13px] text-deepseek-text transition-colors hover:bg-deepseek-hover">
            <Pencil size={14} className="text-deepseek-textSecondary" />{t('chatsPage.rename')}
          </button>
          <div className="mx-2 my-1 h-px bg-deepseek-border" />
          <button role="menuitem" onClick={() => { setDeleteIds([menuChat.id]); setActiveMenuId(null); }} className="flex items-center gap-2.5 px-3 py-2 text-left text-[13px] text-danger transition-colors hover:bg-danger-subtle">
            <Trash2 size={14} />{t('chatsPage.delete')}
          </button>
        </div>
      )}

      <Modal
        isOpen={!!renameChat}
        onClose={() => setRenameChat(null)}
        title={t('chatsPage.renameTitle')}
        size="sm"
        footer={<>
          <button className={secondaryButton} onClick={() => setRenameChat(null)}>{t('chatsPage.cancel')}</button>
          <button className={primaryButton} disabled={!renameChat?.title.trim()} onClick={handleRenameSubmit}>{t('chatsPage.save')}</button>
        </>}
      >
        <input
          autoFocus
          aria-label={t('chatsPage.renameTitle')}
          value={renameChat?.title || ''}
          onFocus={e => e.currentTarget.select()}
          onChange={e => setRenameChat(prev => prev && { ...prev, title: e.target.value })}
          onKeyDown={e => { if (e.key === 'Enter') { e.preventDefault(); handleRenameSubmit(); } }}
          className="field-control"
        />
      </Modal>

      <Modal
        isOpen={!!deleteIds}
        onClose={() => setDeleteIds(null)}
        title={deleteIds && deleteIds.length > 1 ? t('chatsPage.deleteSelectedTitle', { count: deleteIds.length }) : t('chatsPage.deleteTitle')}
        size="sm"
        footer={<>
          <button className={secondaryButton} onClick={() => setDeleteIds(null)}>{t('chatsPage.cancel')}</button>
          <button className={dangerButton} onClick={confirmDelete}>{t('chatsPage.delete')}</button>
        </>}
      >
        <p className="text-[13px] text-deepseek-textSecondary">{t('chatsPage.deleteHint')}</p>
      </Modal>
    </div>
  );
};

export default ChatsPage;
