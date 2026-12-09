import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import WorkDetails from './WorkDetails';
import { fileChangeOf, shortPath } from './FileChangeView';
import { useGeneralSettingsStore } from '../../stores/useGeneralSettingsStore';
import { useWorkspaceModeStore } from '../../stores/useWorkspaceModeStore';
import { useUIStore } from '../../stores/useUIStore';

vi.mock('../../components/MarkdownRenderer', () => ({ default: ({ content }: { content: string }) => <p>{content}</p> }));

beforeEach(() => {
  useUIStore.setState({ language: 'en' });
  useWorkspaceModeStore.setState({ mode: 'code' });
  useGeneralSettingsStore.setState({ workDetailsByMode: { chat: 'standard', work: 'standard', study: 'standard', code: 'detailed' }, showCodingView: true });
});

const path = '/home/me/work/sample-repo/src/math.ts';
const fileChange = {
  version: 1, path, verified: true, added: 1, removed: 1, truncated: false, format_notes: [],
  rows: [
    { kind: 'context', text: 'export function add(a, b) {', old_line: 1, new_line: 1 },
    { kind: 'removed', text: '  return a - b;', old_line: 2, new_line: null },
    { kind: 'added', text: '  return a + b;', old_line: null, new_line: 2 },
    { kind: 'context', text: '// tail', old_line: 40, new_line: 40 },
  ],
};
const write = (result: unknown, status = 'done') => ({ role: 'assistant', content: '', toolCalls: [{
  id: 'w1', name: 'Write', status, input: { file_path: path, content: 'export function add(a, b) {\n  return a + b;\n}' }, result,
}], processSteps: [{ id: 'tool:w1', kind: 'tool', toolId: 'w1' }] });

it('shows the recorded diff instead of the raw arguments and result JSON', () => {
  render(<WorkDetails message={write(JSON.stringify({ bytes_written: 42, content: 'Successfully wrote', file_change: fileChange }))} index={0} live={false} />);
  fireEvent.click(screen.getByRole('button', { name: /^Edited files/ }));
  const row = screen.getByRole('button', { name: /Write · …\/sample-repo\/src\/math\.ts/ });
  expect(row.querySelector(`[title="${path}"]`)).not.toBeNull();
  fireEvent.click(row);
  expect(screen.getByText('return a - b;', { normalizer: s => s.trim() }).closest('tr')).toHaveClass('bg-danger-subtle');
  expect(screen.getByText('return a + b;', { normalizer: s => s.trim() }).closest('tr')).toHaveClass('bg-success-subtle');
  expect(screen.getByText('⋯')).toBeInTheDocument();
  expect(screen.getByText('+1')).toBeInTheDocument();
  expect(screen.getByText('−1')).toBeInTheDocument();
  expect(screen.queryByText(/bytes_written/)).not.toBeInTheDocument();
  expect(screen.queryByText(/"content"/)).not.toBeInTheDocument();
});

it('keeps the error output for a failed edit', () => {
  render(<WorkDetails message={write('Permission denied writing math.ts', 'error')} index={0} live={false} />);
  fireEvent.click(screen.getByRole('button', { name: /^Edited files/ }));
  fireEvent.click(screen.getByRole('button', { name: /Write/ }));
  expect(screen.getByText('Permission denied writing math.ts')).toBeInTheDocument();
});

it('parses file_change from objects and JSON strings and rejects other results', () => {
  expect(fileChangeOf({ file_change: fileChange })?.added).toBe(1);
  expect(fileChangeOf(JSON.stringify({ file_change: { path, notice: 'Diff omitted' } }))?.notice).toBe('Diff omitted');
  expect(fileChangeOf('Successfully wrote')).toBeNull();
  expect(fileChangeOf({ file_change: { path } })).toBeNull();
  expect(shortPath(path)).toBe('…/sample-repo/src/math.ts');
  expect(shortPath('src/math.ts')).toBe('src/math.ts');
});
