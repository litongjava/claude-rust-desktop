import { expect, it } from 'vitest';
import { normalizeMessageDocuments } from './messageHelpers';

const message = {
  documents: [{ id: 'report', title: 'Report', filename: 'report.pdf', url: '/r.pdf' }],
  toolCalls: [
    { name: 'Write', input: { file_path: '/repo/README.md', content: '# Old' } },
    { name: 'Edit', input: { file_path: '/repo/README.md', old_string: 'Old', new_string: 'New' } },
    { name: 'Write', input: { file_path: '/repo/src/main.ts', content: 'export {}' } },
  ],
};

it('turns previewable written files into document cards by default', () => {
  const docs = normalizeMessageDocuments(message);
  expect(docs.map(doc => doc.filename)).toEqual(['report.pdf', 'README.md']);
  expect(docs[1].content).toBe('# New');
});

it('keeps attached documents but skips written files when includeWrites is false', () => {
  expect(normalizeMessageDocuments(message, { includeWrites: false }).map(doc => doc.filename)).toEqual(['report.pdf']);
});
