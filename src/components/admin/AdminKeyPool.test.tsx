import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useUIStore } from '../../stores/useUIStore';
import AdminKeyPool from './AdminKeyPool';

vi.mock('../../adminApi', () => ({
  getKeys: vi.fn().mockResolvedValue([]),
  getPoolStatus: vi.fn().mockResolvedValue([]),
  getUpstreamRoutes: vi.fn().mockResolvedValue({ routes: {} }),
  getRecharges: vi.fn().mockResolvedValue([]),
}));

it('guides an admin from an empty pool to the key form and validates required fields', async () => {
  useUIStore.getState().setLanguage('en');
  render(<AdminKeyPool />);
  expect(screen.getByRole('heading', { name: 'Key pool' })).toBeInTheDocument();
  expect(await screen.findByText('No keys yet. Add a key to start routing requests.')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Add key' }));
  expect(screen.getByPlaceholderText('API key (required)')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Save key' }));
  expect(screen.getByText('Enter the API key and base URL.')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Top-up history (0)' }));
  expect(await screen.findByText('No top-ups yet. Record a top-up to track spending.')).toBeInTheDocument();
});
