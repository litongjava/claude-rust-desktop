import { act, fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { getModels } from '../../adminApi';
import { translate } from '../../locales';
import { useUIStore } from '../../stores/useUIStore';
import AdminModels from './AdminModels';

vi.mock('../../adminApi', () => ({
  getModels: vi.fn().mockResolvedValue([]),
  getCommonModelsConfig: vi.fn().mockResolvedValue({ model_ids: [] }),
}));

it('explains the empty model list and validates the home page model selection', async () => {
  useUIStore.getState().setLanguage('en');
  render(<AdminModels />);
  expect(screen.getByRole('heading', { name: 'Models' })).toBeInTheDocument();
  expect(await screen.findByText('No models yet. Add a model to configure it.')).toBeInTheDocument();
  expect(screen.getByText('Home page model 3')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Save home page models' }));
  expect(screen.getByText('Choose all three home page models.')).toBeInTheDocument();
});

it('translates a load error without fetching the models again when the language changes', async () => {
  vi.mocked(getModels).mockClear().mockRejectedValueOnce(null);
  useUIStore.getState().setLanguage('en');
  render(<AdminModels />);
  expect(await screen.findByText('Could not load models. Select Refresh to try again.')).toBeInTheDocument();
  act(() => useUIStore.getState().setLanguage('zh'));
  expect(screen.getByText(translate('zh', 'adminPages.models.loadError'))).toBeInTheDocument();
  expect(getModels).toHaveBeenCalledTimes(1);
});
