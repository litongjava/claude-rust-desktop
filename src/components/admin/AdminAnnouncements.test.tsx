import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { addAnnouncement, getAnnouncements } from '../../adminApi';
import { useUIStore } from '../../stores/useUIStore';
import AdminAnnouncements from './AdminAnnouncements';

vi.mock('../../adminApi', () => ({ getAnnouncements: vi.fn(), addAnnouncement: vi.fn() }));

it('labels the empty announcement list and publishes the text entered by the admin', async () => {
  useUIStore.getState().setLanguage('en');
  const item = { id: 7, title: 'Release notes', content: 'Server-supplied text', is_active: 1 };
  vi.mocked(getAnnouncements).mockResolvedValueOnce([]).mockResolvedValue([item]);
  render(<AdminAnnouncements />);
  expect(screen.getByRole('heading', { name: 'Announcements' })).toBeInTheDocument();
  expect(await screen.findByText('No announcements yet. Add one to share an update.')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Add announcement' }));
  fireEvent.change(screen.getByPlaceholderText('Announcement title (required)'), { target: { value: item.title } });
  fireEvent.change(screen.getByPlaceholderText('Announcement text (required)'), { target: { value: item.content } });
  fireEvent.click(screen.getByRole('button', { name: 'Save announcement' }));
  expect(await screen.findByText('Published')).toBeInTheDocument();
  expect(addAnnouncement).toHaveBeenCalledWith({ title: item.title, content: item.content, is_active: 1 });
  expect(screen.getByText(item.content)).toBeInTheDocument();
});
