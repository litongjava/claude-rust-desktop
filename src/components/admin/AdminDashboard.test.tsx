import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { getDashboard, getStatsTrends } from '../../adminApi';
import { useUIStore } from '../../stores/useUIStore';
import AdminDashboard from './AdminDashboard';

vi.mock('../../adminApi', () => ({
  getDashboard: vi.fn(),
  getStatsTrends: vi.fn().mockResolvedValue([]),
  getStatsCost: vi.fn().mockResolvedValue({ dailyCost: [] }),
}));

// jsdom has no chart dimensions. Exercise the dashboard controls, not SVG layout.
vi.mock('recharts', async (load) => ({
  ...await load<typeof import('recharts')>(),
  ResponsiveContainer: () => null,
}));

beforeEach(() => useUIStore.getState().setLanguage('en'));

it('labels dashboard metrics and updates the selected trend period', async () => {
  vi.mocked(getDashboard).mockResolvedValue({
    totalUsers: 12, todayNewUsers: 1, todayMessages: 3, todayTokensInput: 4000,
    todayTokensOutput: 350, keyPool: { total: 5, healthy: 3, down: 2 }, activeSubscriptions: 8,
  });
  render(<AdminDashboard />);
  expect(await screen.findByRole('heading', { name: 'Dashboard' })).toBeInTheDocument();
  expect(screen.getByText('Keys currently down: 2')).toBeInTheDocument();
  expect(screen.getByText('4.0K')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: '7 days' }));
  await waitFor(() => expect(getStatsTrends).toHaveBeenLastCalledWith(7));
});

it('shows recovery guidance when the dashboard request fails without a message', async () => {
  vi.mocked(getDashboard).mockRejectedValue(new Error());
  render(<AdminDashboard />);
  expect(await screen.findByRole('alert')).toHaveTextContent('Could not load the dashboard. Refresh the page to try again.');
});
