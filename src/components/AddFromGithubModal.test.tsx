import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useUIStore } from '../stores/useUIStore';
import AddFromGithubModal from './AddFromGithubModal';

vi.mock('../api', () => ({
  getGithubStatus: vi.fn().mockResolvedValue({ connected: true }),
  getGithubRepos: vi.fn().mockResolvedValue([]),
  getGithubContents: vi.fn().mockRejectedValue(null),
  getGithubTree: vi.fn().mockResolvedValue({ tree: [] }),
}));

it('offers a URL when no repositories are listed and explains a file loading failure', async () => {
  useUIStore.getState().setLanguage('en');
  render(<AddFromGithubModal isOpen onClose={vi.fn()} onConfirm={vi.fn()} />);
  expect(screen.getByRole('heading', { name: 'Add content from GitHub' })).toBeInTheDocument();
  await screen.findByText('Select a repository or paste a GitHub URL to browse files.');
  fireEvent.click(screen.getByRole('button', { name: 'Select a repository' }));
  expect(await screen.findByText('No repositories found. Paste a GitHub URL to open one.')).toBeInTheDocument();
  fireEvent.click(screen.getByTitle('Paste a GitHub URL'));
  fireEvent.change(screen.getByRole('textbox'), { target: { value: 'https://github.com/team/example' } });
  fireEvent.click(screen.getByRole('button', { name: 'Open repository' }));
  expect(await screen.findByText('Could not load the files. Check repository access and try again.')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Add to chat' })).toBeDisabled();
});
