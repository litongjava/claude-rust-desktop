import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { useUIStore } from '../stores/useUIStore';
import CostTracker from './CostTracker';

afterEach(() => vi.unstubAllGlobals());

it('shows the daily warning and marks an unset monthly budget as unlimited', async () => {
  useUIStore.getState().setLanguage('en');
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true, json: async () => ({
    total_tokens: 80, total_cost: 0.03, session_count: 1, daily_trend: [], model_breakdown: {},
    usage_stats: { daily_usage: 80, daily_budget: 100, daily_percent: 80,
      monthly_usage: 80, monthly_budget: null, monthly_percent: null },
  }) }));
  render(<CostTracker />);
  fireEvent.click(screen.getByRole('button', { name: 'Cost dashboard' }));
  expect(await screen.findByText('You have used 80% of your daily budget.')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Budget settings' }));
  expect(screen.getByLabelText('Daily token budget')).toHaveValue(100);
  const monthly = screen.getByLabelText('Monthly token budget');
  expect(monthly).toHaveValue(null);
  expect(monthly).toHaveAttribute('placeholder', 'No limit');
  expect(screen.getByRole('button', { name: 'Save budget' })).toBeInTheDocument();
});
