import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useUIStore } from '../stores/useUIStore';
import AnalyticsPanel from './AnalyticsPanel';

vi.mock('../api', () => ({
  getAnalyticsSummary: vi.fn().mockResolvedValue({ success: false }),
  getAnalyticsRange: vi.fn().mockResolvedValue({ success: true, stats: [] }),
  getAnalyticsEventCounts: vi.fn().mockResolvedValue({ success: true, counts: [
    { event_type: 'message_sent', count: 2 }, { event_type: 'custom_event', count: 1 },
  ] }),
  getAnalyticsRecentEvents: vi.fn().mockResolvedValue({ success: true, events: [] }),
}));
vi.mock('./CostTracker', () => ({ default: () => null }));

it('labels known events, preserves custom events and suggests what to do when there is no activity', async () => {
  useUIStore.getState().setLanguage('en');
  render(<AnalyticsPanel onClose={vi.fn()} />);
  expect(screen.getByRole('heading', { name: 'Usage statistics' })).toBeInTheDocument();
  expect(await screen.findByText('Message sent')).toBeInTheDocument();
  expect(screen.getByText('custom_event')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Trends' }));
  expect(screen.getByRole('heading', { name: 'Output tokens over time' })).toBeInTheDocument();
  expect(screen.getAllByText(/No activity in this period\./)).toHaveLength(4);
  fireEvent.click(screen.getByRole('button', { name: 'Events' }));
  expect(screen.getByText('No events yet. Send a message to see activity here.')).toBeInTheDocument();
});
