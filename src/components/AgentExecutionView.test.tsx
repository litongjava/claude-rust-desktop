import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useUIStore } from '../stores/useUIStore';
import AgentExecutionView from './AgentExecutionView';

vi.mock('../api', () => ({ getSkills: vi.fn().mockResolvedValue([]) }));

it('shows English guidance for empty activity and installed skills', async () => {
  useUIStore.getState().setLanguage('en');
  const onClose = vi.fn();
  render(<AgentExecutionView onClose={onClose} />);

  expect(screen.getByText('No activity yet')).toBeInTheDocument();
  expect(screen.getByText('Send a message to see the agent’s steps here as they happen.')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Close' })).toBeInTheDocument();

  fireEvent.click(screen.getByRole('button', { name: 'Skills marketplace' }));
  expect(await screen.findByText('No skills installed yet. Explore the recommended integrations above.')).toBeInTheDocument();
  expect(screen.getByText('0 installed')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Close' }));
  expect(onClose).toHaveBeenCalledOnce();
});
