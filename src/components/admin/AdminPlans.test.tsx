import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useUIStore } from '../../stores/useUIStore';
import AdminPlans from './AdminPlans';

vi.mock('../../adminApi', () => ({ getPlans: vi.fn().mockResolvedValue([]) }));

it('offers to add a plan and identifies the required fields when saving', async () => {
  useUIStore.getState().setLanguage('en');
  render(<AdminPlans />);
  expect(screen.getByRole('heading', { name: 'Plans' })).toBeInTheDocument();
  expect(await screen.findByText('No plans yet. Add a plan to offer a subscription.')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Add plan' }));
  expect(screen.getByPlaceholderText('For example, 49.00')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Save plan' }));
  expect(screen.getByText('Enter a plan name, price and quota in US dollars.')).toBeInTheDocument();
});
