import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { redeemCode } from '../api';
import { useUIStore } from '../stores/useUIStore';
import UpgradePlan from './UpgradePlan';

vi.mock('../api', () => ({
  getPlans: vi.fn().mockResolvedValue([{
    id: 3, name: '专业月卡', description: 'Catalog description', price: 3000,
    duration_days: 30, token_quota: 50000, window_budget: 1, weekly_budget: 2,
  }]),
  getUserUsage: vi.fn().mockResolvedValue({}),
  getUserModels: vi.fn().mockResolvedValue({ all: [] }),
  redeemCode: vi.fn().mockRejectedValue(new Error()),
}));

it('translates plan details and redemption errors without changing catalog names or codes', async () => {
  useUIStore.getState().setLanguage('en');
  render(<UpgradePlan onClose={vi.fn()} />);
  expect(await screen.findByRole('heading', { name: 'Choose a plan' })).toBeInTheDocument();
  expect(screen.getByText('Popular')).toBeInTheDocument();
  fireEvent.click(screen.getByText('View details'));
  expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent('专业月卡');
  expect(screen.getByText('Catalog description')).toBeInTheDocument();
  expect(screen.getByRole('heading', { name: 'Estimated turns with Opus 4.6' })).toBeInTheDocument();
  expect(screen.getByText('Total for 30 days')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Close' }));
  fireEvent.change(screen.getByPlaceholderText('Enter your redemption code'), { target: { value: 'abcdefghijklmnop' } });
  fireEvent.click(screen.getByRole('button', { name: 'Redeem code' }));
  expect(await screen.findByText('Could not redeem the code. Check the code and try again.')).toBeInTheDocument();
  expect(redeemCode).toHaveBeenCalledWith('ABCD-EFGH-IJKL-MNOP');
});
