import { render, screen } from '@testing-library/react';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { expect, it, vi } from 'vitest';
import { getUserProfile } from '../../api';
import { useUIStore } from '../../stores/useUIStore';
import AdminLayout from './AdminLayout';

vi.mock('../../api', () => ({ getUserProfile: vi.fn() }));

function openAdmin() {
  useUIStore.getState().setLanguage('en');
  return render(
    <MemoryRouter initialEntries={['/admin']}>
      <Routes>
        <Route path="/admin" element={<AdminLayout />} />
        <Route path="/login" element={<div>Sign-in destination</div>} />
      </Routes>
    </MemoryRouter>,
  );
}

it('shows the access check and then the translated admin navigation', async () => {
  vi.mocked(getUserProfile).mockResolvedValueOnce({ role: 'admin' });
  openAdmin();
  expect(screen.getByText('Checking admin access…')).toBeInTheDocument();
  expect(await screen.findByRole('heading', { name: 'Administration' })).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Redemption codes' })).toBeInTheDocument();
});

it('keeps the admin navigation hidden when the access check fails', async () => {
  vi.mocked(getUserProfile).mockRejectedValueOnce(new Error('offline'));
  openAdmin();
  expect(await screen.findByText('Sign-in destination')).toBeInTheDocument();
  expect(screen.queryByRole('navigation')).not.toBeInTheDocument();
});
