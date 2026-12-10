import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { useUIStore } from '../../stores/useUIStore';
import SkillCard from './SkillCard';

beforeEach(() => useUIStore.getState().setLanguage('en'));

const skill = { id: 'wireframe', name: 'Wireframe', description: 'Sketch a screen', category: 'design' };

it('shows the default mode without badges when a skill has no metadata', () => {
  const onSelect = vi.fn();
  render(<SkillCard skill={skill} isSelected={false} onSelect={onSelect} onViewDetail={vi.fn()} />);
  expect(screen.getByText('Prototype')).toBeInTheDocument();
  expect(screen.queryByText('Featured')).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Use this skill' }));
  expect(onSelect).toHaveBeenCalledWith(skill);
});

it('translates metadata and selection without changing the skill passed to the detail view', () => {
  const featured = { ...skill, od_metadata: { mode: 'deck', fidelity: 'high-fidelity', scenario: 'hr', platform: 'mobile', featured: 1 } };
  const onViewDetail = vi.fn();
  const onSelect = vi.fn();
  render(<SkillCard skill={featured} isSelected onSelect={onSelect} onViewDetail={onViewDetail} />);
  for (const label of ['Featured', 'Slides', 'High fidelity', 'Human resources', 'Mobile']) {
    expect(screen.getByText(label)).toBeInTheDocument();
  }
  expect(screen.getByRole('button', { name: 'Selected' })).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'View details' }));
  expect(onViewDetail).toHaveBeenCalledWith(featured);
  expect(onSelect).not.toHaveBeenCalled();
});
