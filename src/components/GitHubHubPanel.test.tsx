import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useUIStore } from '../stores/useUIStore';
import { invokeDesktop } from '../platform/native';
import GitHubHubPanel from './GitHubHubPanel';

vi.mock('../platform/native', async (load) => ({
  ...await load<typeof import('../platform/native')>(), invokeDesktop: vi.fn(),
}));

it('explains how to watch a repository and names both repositories in integration ideas', async () => {
  useUIStore.getState().setLanguage('en');
  vi.mocked(invokeDesktop).mockResolvedValue(['one', 'two'].map((name, id) => ({
    id, full_name: `team/${name}`, language: 'Rust',
  })));
  render(<GitHubHubPanel onClose={vi.fn()} />);
  expect(screen.getByText('GitHub hub')).toBeInTheDocument();
  fireEvent.click(await screen.findByRole('checkbox', { name: 'Select team/one' }));
  fireEvent.click(screen.getByRole('checkbox', { name: 'Select team/two' }));
  fireEvent.click(screen.getByRole('button', { name: 'Watched' }));
  expect(screen.getByText(/No watched repositories yet\./)).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Integrations' }));
  fireEvent.click(screen.getByRole('button', { name: 'Analyze selected repositories (2)' }));
  expect(screen.getByText('Use the plugin system from team/one in team/two.')).toBeInTheDocument();
  expect(screen.getByText('Suggestions: 8')).toBeInTheDocument();
});
