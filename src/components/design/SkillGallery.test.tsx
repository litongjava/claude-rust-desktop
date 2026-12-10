import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { skillService } from '../../services/previewService';
import { useUIStore } from '../../stores/useUIStore';
import SkillGallery from './SkillGallery';

vi.mock('../../services/previewService', () => ({ skillService: {
  listDesignSkillsDetailed: vi.fn(), getDesignStats: vi.fn().mockRejectedValue(new Error('Offline')),
} }));

beforeEach(() => {
  useUIStore.getState().setLanguage('en');
  localStorage.removeItem('design_skills_cache');
});

it('shows recovery guidance for an empty search and restores the skills when cleared', async () => {
  vi.mocked(skillService.listDesignSkillsDetailed).mockResolvedValue([
    { id: 'deck', name: 'Pitch deck', description: 'Prepare slides', category: 'design', od_metadata: { mode: 'deck' } },
  ]);
  render(<SkillGallery onSkillSelect={vi.fn()} onGenerateWithSkill={vi.fn()} />);
  const search = await screen.findByRole('textbox', { name: 'Search by skill name, description, or example prompt' });
  fireEvent.change(search, { target: { value: 'absent' } });
  expect(screen.getByText('No matching design skills')).toBeInTheDocument();
  expect(screen.getByText('Change your filters or try another search term.')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Clear search' }));
  fireEvent.click(screen.getByRole('button', { name: 'Filters' }));
  fireEvent.click(screen.getByRole('button', { name: 'Slides' }));
  expect(screen.getByText('Matching skills: 1')).toBeInTheDocument();
  expect(screen.getByRole('heading', { name: 'Pitch deck' })).toBeInTheDocument();
});
