import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { beforeEach, expect, it, vi } from 'vitest';
import CodeWorkspace from './CodeWorkspace';
import { getProjects, writeFileContent } from '../api';
import { getWorkspaceRoots, listWorkspaceTree, readWorkspaceFile } from '../api/workspaceFiles';
import { useUIStore } from '../stores/useUIStore';

vi.mock('../api', () => ({ getProjects: vi.fn(), writeFileContent: vi.fn() }));
vi.mock('../api/workspaceFiles', () => ({
  getWorkspaceRoots: vi.fn(), listWorkspaceTree: vi.fn(), readWorkspaceFile: vi.fn(), searchWorkspaceFiles: vi.fn(),
}));

const project = { id: 'p1', name: 'Repo', workspace_path: '/work/repo', folders: [], is_archived: 0 };
const renderPage = () => render(<MemoryRouter><CodeWorkspace /></MemoryRouter>);

beforeEach(() => {
  vi.clearAllMocks();
  useUIStore.setState({ language: 'en' });
  vi.mocked(getProjects).mockResolvedValue([project] as never);
  vi.mocked(getWorkspaceRoots).mockResolvedValue({ roots: [{ rootId: 'r1', name: 'repo', path: '/work/repo' }] });
  vi.mocked(listWorkspaceTree).mockResolvedValue({ truncated: false, entries: [{ rootId: 'r1', name: 'README.md', relativePath: 'README.md', kind: 'file', size: 5 }] });
  vi.mocked(readWorkspaceFile).mockResolvedValue({ rootId: 'r1', relativePath: 'README.md', path: '/work/repo/README.md', content: 'hello', size: 5, binary: false, truncated: false, notice: null });
  vi.mocked(writeFileContent).mockResolvedValue({ success: true } as never);
});

it('browses the only project lazily and saves edits with Ctrl+S', async () => {
  renderPage();
  fireEvent.click(await screen.findByText('README.md'));
  const editor = await screen.findByRole('textbox', { name: 'README.md' });
  expect(editor).toHaveValue('hello');
  expect(listWorkspaceTree).toHaveBeenCalledWith({ projectId: 'p1' }, 'r1', '');
  fireEvent.change(editor, { target: { value: 'hello world' } });
  expect(screen.getByText('Unsaved changes')).toBeInTheDocument();
  fireEvent.keyDown(editor, { key: 's', ctrlKey: true });
  await waitFor(() => expect(writeFileContent).toHaveBeenCalledWith('/work/repo/README.md', 'hello world'));
  expect(await screen.findByText('Saved')).toBeInTheDocument();
});

it('keeps binary or truncated files read-only', async () => {
  vi.mocked(readWorkspaceFile).mockResolvedValue({ rootId: 'r1', relativePath: 'README.md', path: '/work/repo/README.md', content: null, size: 5, binary: true, truncated: false, notice: null });
  renderPage();
  fireEvent.click(await screen.findByText('README.md'));
  expect(await screen.findByText(/Read-only/)).toBeInTheDocument();
  expect(screen.getByRole('textbox', { name: 'README.md' })).toHaveAttribute('readonly');
});

it('asks before closing a tab with unsaved changes', async () => {
  const confirm = vi.spyOn(window, 'confirm').mockReturnValue(false);
  renderPage();
  fireEvent.click(await screen.findByText('README.md'));
  fireEvent.change(await screen.findByRole('textbox', { name: 'README.md' }), { target: { value: 'changed' } });
  fireEvent.click(screen.getByRole('button', { name: 'Close README.md' }));
  expect(confirm).toHaveBeenCalled();
  expect(screen.getByRole('textbox', { name: 'README.md' })).toHaveValue('changed');
});

it('points to the Projects page when no project has a folder', async () => {
  vi.mocked(getProjects).mockResolvedValue([]);
  renderPage();
  expect(await screen.findByRole('button', { name: 'Go to Projects' })).toBeInTheDocument();
  expect(getWorkspaceRoots).not.toHaveBeenCalled();
});
