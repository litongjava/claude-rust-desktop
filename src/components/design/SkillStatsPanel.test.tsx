import { render, screen } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { skillService } from '../../services/previewService';
import { useUIStore } from '../../stores/useUIStore';
import SkillStatsPanel from './SkillStatsPanel';

vi.mock('../../services/previewService', () => ({ skillService: { getDesignStats: vi.fn() } }));

beforeEach(() => useUIStore.getState().setLanguage('en'));

it('identifies sample data when the statistics request fails', async () => {
  vi.mocked(skillService.getDesignStats).mockRejectedValue(new Error('Offline'));
  render(<SkillStatsPanel totalSkills={0} />);
  expect(screen.getByText('Loading statistics…')).toBeInTheDocument();
  expect(await screen.findByText('Design statistics')).toBeInTheDocument();
  expect(screen.getByText('Sample data')).toBeInTheDocument();
  expect(screen.getByText('Showing local sample data')).toBeInTheDocument();
});

it('translates known modes and keeps custom scenario names from the service', async () => {
  vi.mocked(skillService.getDesignStats).mockResolvedValue({
    total_design_skills: 2, featured_skills: 0, by_mode: { video: 2 }, by_scenario: { Storyboards: 2 },
    by_fidelity: {}, by_platform: { desktop: 2 },
    today_usage: { date: '2026-12-10', today_messages: 0, today_conversations: 0, today_tokens: 0 },
    caveman: { total_segments: 0, tokens_saved: 0, total_tokens_processed: 0, avg_compression_ratio: 0 },
  });
  render(<SkillStatsPanel totalSkills={2} />);
  expect(await screen.findByText('Video')).toBeInTheDocument();
  expect(screen.getByText('Storyboards')).toBeInTheDocument();
  expect(screen.queryByText('Sample data')).not.toBeInTheDocument();
});
