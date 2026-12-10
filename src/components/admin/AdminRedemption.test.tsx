import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useUIStore } from '../../stores/useUIStore';
import { copyToClipboard } from '../../utils/clipboard';
import AdminRedemption from './AdminRedemption';

vi.mock('../../adminApi', () => ({
  getPlans: vi.fn().mockResolvedValue([{ id: 1, name: 'Team', is_active: 1 }]),
  getRedemptionCodes: vi.fn().mockResolvedValue({ codes: [], stats: {}, pagination: { total: 0 } }),
  generateRedemptionCodes: vi.fn().mockResolvedValue({ codes: ['TEST-123'] }),
}));
vi.mock('../../utils/clipboard', () => ({ copyToClipboard: vi.fn().mockResolvedValue(true) }));

it('shows the empty list and copies the generated code with redemption instructions', async () => {
  useUIStore.getState().setLanguage('en');
  render(<AdminRedemption />);
  expect(screen.getByRole('heading', { name: 'Redemption codes' })).toBeInTheDocument();
  const generate = await screen.findByRole('button', { name: 'Generate code for Team' });
  expect(screen.getByText('No codes found. Generate codes or change the filters.')).toBeInTheDocument();
  expect(screen.getByText('Unused: 0')).toBeInTheDocument();
  fireEvent.click(generate);
  expect(await screen.findByRole('button', { name: 'Copied' })).toBeInTheDocument();
  expect(copyToClipboard).toHaveBeenCalledWith(
    'Your redemption code: TEST-123\nCreate a DeepSeek Code account, then redeem the code in your user panel to activate your plan.',
  );
});
