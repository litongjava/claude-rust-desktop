import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { useUIStore } from '../stores/useUIStore';
import SwarmCollaboration from './SwarmCollaboration';

vi.mock('../api', () => ({ multiagentWorkflowStream: vi.fn() }));
afterEach(() => vi.useRealTimers());

it('invites a task, then labels the generated plan, roles and progress', async () => {
  useUIStore.getState().setLanguage('en');
  vi.useFakeTimers();
  render(<SwarmCollaboration />);
  expect(screen.getByRole('heading', { name: 'Swarm collaboration', level: 2 })).toBeInTheDocument();
  expect(screen.getByText('Describe a complex task to split it into subtasks that agents can run in parallel.')).toBeInTheDocument();
  const analyze = screen.getByRole('button', { name: 'Analyze and plan' });
  expect(analyze).toBeDisabled();
  fireEvent.change(screen.getByRole('textbox'), { target: { value: 'Design and build a system to optimize, integrate and deploy a workflow' } });
  fireEvent.click(analyze);
  await act(() => vi.advanceTimersByTimeAsync(1000));
  expect(screen.getByText('Analyze the requirements and make a plan')).toBeInTheDocument();
  expect(screen.getAllByText('Planner #1')).toHaveLength(2);
  expect(screen.getByText('Agents finished: 0/8')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Start swarm' })).toBeEnabled();
});
