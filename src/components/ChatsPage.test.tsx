import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import ChatsPage, { formatRelativeTime } from './ChatsPage';
import { deleteConversation, getConversations, updateConversation } from '../api';
import { useUIStore } from '../stores/useUIStore';
import { useWorkspaceModeStore } from '../stores/useWorkspaceModeStore';
import en from '../locales/en.json';

vi.mock('../api', () => ({
  getConversations: vi.fn(), deleteConversation: vi.fn(), updateConversation: vi.fn(), getProjects: vi.fn(),
}));

const now = new Date().toISOString();
const renderPage = async () => {
  render(<MemoryRouter><ChatsPage /></MemoryRouter>);
  return screen.findByText('Release notes');
};

describe('ChatsPage', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useUIStore.setState({ language: 'en' });
    useWorkspaceModeStore.setState({ mode: 'home' } as never);
    vi.mocked(getConversations).mockResolvedValue([
      { id: 'a', title: 'Release notes', updated_at: now },
      { id: 'b', title: 'Bug triage', updated_at: now },
    ] as never);
    vi.mocked(deleteConversation).mockResolvedValue(undefined as never);
    vi.mocked(updateConversation).mockResolvedValue({} as never);
  });

  it('asks for confirmation before deleting a chat from its menu', async () => {
    await renderPage();
    expect(screen.getByText('2 chats')).toBeInTheDocument();
    fireEvent.click(screen.getAllByRole('button', { name: en.chatsPage.more })[0]);
    fireEvent.click(screen.getByRole('menuitem', { name: en.chatsPage.delete }));
    expect(deleteConversation).not.toHaveBeenCalled();
    const dialog = screen.getByRole('dialog', { name: en.chatsPage.deleteTitle });
    fireEvent.click(within(dialog).getByRole('button', { name: en.chatsPage.delete }));
    await waitFor(() => expect(deleteConversation).toHaveBeenCalledWith('a'));
    await waitFor(() => expect(screen.queryByText('Release notes')).not.toBeInTheDocument());
    expect(screen.getByText('1 chat')).toBeInTheDocument();
  });

  it('cancels a delete without removing the chat', async () => {
    await renderPage();
    fireEvent.click(screen.getAllByRole('button', { name: en.chatsPage.more })[0]);
    fireEvent.click(screen.getByRole('menuitem', { name: en.chatsPage.delete }));
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: en.chatsPage.cancel }));
    expect(deleteConversation).not.toHaveBeenCalled();
    expect(screen.getByText('Release notes')).toBeInTheDocument();
  });

  it('renames a chat', async () => {
    await renderPage();
    fireEvent.click(screen.getAllByRole('button', { name: en.chatsPage.more })[1]);
    fireEvent.click(screen.getByRole('menuitem', { name: en.chatsPage.rename }));
    const input = within(screen.getByRole('dialog')).getByRole('textbox');
    fireEvent.change(input, { target: { value: 'Incident review' } });
    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => expect(updateConversation).toHaveBeenCalledWith('b', { title: 'Incident review' }));
    expect(screen.getByText('Incident review')).toBeInTheDocument();
  });

  it('shows the empty search state and localizes the page', async () => {
    useUIStore.setState({ language: 'zh-TW' });
    render(<MemoryRouter><ChatsPage /></MemoryRouter>);
    await screen.findByText('Release notes');
    expect(screen.getByRole('heading', { name: '對話' })).toBeInTheDocument();
    fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'zzz' } });
    expect(screen.getByText('沒有符合的對話。')).toBeInTheDocument();
  });

  it('formats relative time in the interface language', () => {
    const base = Date.parse('2026-12-08T12:00:00Z');
    expect(formatRelativeTime('2026-12-08T09:00:00Z', 'en-US', base)).toBe('3 hours ago');
    expect(formatRelativeTime('2026-12-08T11:00:00Z', 'en-US', base)).toBe('1 hour ago');
    expect(formatRelativeTime('2026-12-07T12:00:00Z', 'zh-CN', base)).toBe('昨天');
    expect(formatRelativeTime('', 'en-US', base)).toBe('');
  });
});
