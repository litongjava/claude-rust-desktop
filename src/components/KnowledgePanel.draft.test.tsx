import { expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { invokeDesktop } from '../platform/native';
import KnowledgePanel from './KnowledgePanel';

vi.mock('../platform/native', () => ({ invokeDesktop: vi.fn() }));
vi.mock('../hooks/useI18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }));

const sample = {
  id: 'first', title: 'Checklist', content: 'Review', tags: ['handover'], links: [], backlinks: [],
  created_at: '', updated_at: '', source: 'manual', file_path: null,
};

async function openList(notes: typeof sample[]) {
  const add = vi.fn((node: typeof sample) => { notes.push(node); });
  vi.mocked(invokeDesktop).mockImplementation(async (command, args) => {
    if (command === 'kb_list') return [...notes];
    if (command === 'kb_graph') return { nodes: [...notes], edges: [] };
    if (command === 'kb_add' && args && 'node' in args) return add(args.node as typeof sample);
    throw new Error(`Unexpected command ${command}`);
  });
  render(<KnowledgePanel />);
  click('listView');
  await screen.findByText(notes[0]?.title ?? 'knowledge.empty');
  return add;
}

function click(key: string) {
  fireEvent.click(screen.getByRole('button', { name: `knowledge.${key}` }));
}

it('keeps a new note local until a valid save', async () => {
  const add = await openList([]);
  click('new');
  const title = await screen.findByPlaceholderText('knowledge.titleField');
  expect(add).not.toHaveBeenCalled();
  fireEvent.change(title, { target: { value: '  ' } });
  click('save');
  expect(screen.getByRole('alert')).toHaveTextContent('knowledge.titleRequired');
  expect(title).toBeVisible();
  expect(add).not.toHaveBeenCalled();
  click('cancel');
  expect(title).not.toBeInTheDocument();
  click('new');
  fireEvent.change(screen.getByPlaceholderText('knowledge.titleField'), { target: { value: 'Release' } });
  click('save');
  expect(await screen.findByRole('heading', { name: 'Release' })).toBeVisible();
  await waitFor(() => expect(add).toHaveBeenCalledTimes(1));
});

it('starts with empty fields after selecting a tagged note', async () => {
  const add = await openList([sample]);
  fireEvent.click(screen.getByText(sample.title));
  click('new');
  for (const key of ['titleField', 'content', 'tags']) {
    expect(screen.getByPlaceholderText(`knowledge.${key}`)).toHaveValue('');
  }
  fireEvent.change(screen.getByPlaceholderText('knowledge.titleField'), { target: { value: 'Independent' } });
  click('save');
  expect(await screen.findByRole('heading', { name: 'Independent' })).toBeVisible();
  expect(add).toHaveBeenCalledWith(expect.objectContaining({ title: 'Independent', tags: [] }));
});
