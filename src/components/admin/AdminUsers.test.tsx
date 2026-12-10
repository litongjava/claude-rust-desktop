import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { getUsers } from '../../adminApi';
import { useUIStore } from '../../stores/useUIStore';
import AdminUsers from './AdminUsers';

vi.mock('../../adminApi', () => ({
  getAdminMe: vi.fn().mockResolvedValue({ role: 'admin' }),
  getUsers: vi.fn(),
}));

it('shows user roles and quotas, then suggests another search when there are no matches', async () => {
  vi.mocked(getUsers)
    .mockResolvedValueOnce({ users: [{ id: '1', email: 'team@example.com', role: 'superadmin', token_quota: 10000 }], pagination: { total: 1 } })
    .mockResolvedValueOnce({ users: [], pagination: { total: 0 } });
  useUIStore.getState().setLanguage('en');
  render(<AdminUsers />);
  expect(screen.getByRole('heading', { name: 'Users' })).toBeInTheDocument();
  expect(await screen.findByText('Super administrator')).toBeInTheDocument();
  expect(screen.getByText('$0.00 of $1.00')).toBeInTheDocument();
  fireEvent.change(screen.getByPlaceholderText('Search by email, nickname or ID'), { target: { value: 'missing' } });
  fireEvent.click(screen.getByRole('button', { name: 'Search' }));
  expect(await screen.findByText('No users found. Try another email, nickname or ID.')).toBeInTheDocument();
  expect(getUsers).toHaveBeenLastCalledWith({ page: 1, limit: 20, search: 'missing' });
});
