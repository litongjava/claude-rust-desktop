import { afterEach, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import KnowledgePanel from './KnowledgePanel';

vi.unmock('../platform/native');
vi.mock('../hooks/useI18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }));
afterEach(() => vi.unstubAllGlobals());

it('loads the web list and imports pasted Markdown without a Desktop runtime', async () => {
  expect(window.__TAURI_INTERNALS__).toBeUndefined();
  const note = { id: 'note', title: 'Server note', content: 'Saved text', tags: [], links: [], backlinks: [] };
  const fetch = vi.fn(async (input: RequestInfo | URL, options?: RequestInit) => {
    const path = new URL(String(input), location.origin).pathname;
    if (path.endsWith('/health')) return Response.json({ status: 'healthy', database: true });
    if (path === '/api/auth/status') return Response.json({ authenticated: true, server_mode: true });
    if (path === '/api/knowledge/graph') return Response.json({ nodes: [note], edges: [] });
    if (path === '/api/knowledge') return Response.json([note]);
    if (path === '/api/knowledge/import' && options?.method === 'POST') return Response.json('imported');
    throw new Error(`Unexpected fetch: ${path}`);
  });
  vi.stubGlobal('fetch', fetch);
  render(<KnowledgePanel />);
  fireEvent.click(screen.getByRole('button', { name: 'knowledge.listView' }));
  expect(await screen.findByText('Server note')).toBeVisible();
  expect(screen.queryByRole('note')).not.toBeInTheDocument();
  for (const name of ['new', 'import', 'refresh']) {
    expect(screen.getByRole('button', { name: `knowledge.${name}` })).toBeEnabled();
  }
  fireEvent.click(screen.getByRole('button', { name: 'knowledge.import' }));
  const paste = screen.getByPlaceholderText('knowledge.importPlaceholder');
  const submit = screen.getAllByRole('button', { name: 'knowledge.import' })[1];
  expect(submit).toBeDisabled();
  fireEvent.change(paste, { target: { value: '# Pasted text' } });
  fireEvent.click(submit);
  await waitFor(() => expect(paste).not.toBeInTheDocument());
  const sent = fetch.mock.calls.find(([url]) => String(url).endsWith('/knowledge/import'));
  expect(JSON.parse(String(sent?.[1]?.body))).toEqual({ fileName: expect.stringMatching(/^import-\d+\.md$/), content: '# Pasted text' });
});
