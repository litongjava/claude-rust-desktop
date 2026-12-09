import { Fragment } from 'react';
import { useI18n } from '../../hooks/useI18n';

/** One row of the backend's unified diff (`crates/core/src/tools/file_change.rs`). */
export interface FileChangeRow {
  kind: 'context' | 'added' | 'removed';
  text: string;
  old_line: number | null;
  new_line: number | null;
}
/** Diff metadata a Write, Edit or MultiEdit result carries, read from the file on disk. */
export interface FileChange {
  path: string;
  added?: number;
  removed?: number;
  rows?: FileChangeRow[];
  truncated?: boolean;
  format_notes?: string[];
  /** Set instead of rows when the diff was omitted (binary, too large). */
  notice?: string;
}

/** The `file_change` of a file-edit tool result, which may arrive as a JSON string. */
export function fileChangeOf(result: unknown): FileChange | null {
  let value: any = result;
  if (typeof value === 'string') {
    if (!value.trimStart().startsWith('{')) return null;
    try { value = JSON.parse(value); } catch { return null; }
  }
  const change = value?.file_change;
  if (!change || typeof change !== 'object' || typeof change.path !== 'string') return null;
  if (!Array.isArray(change.rows) && typeof change.notice !== 'string') return null;
  return change as FileChange;
}

/** Long absolute paths keep their last three segments; the full path stays in the tooltip. */
export function shortPath(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length > 3 ? `…/${parts.slice(-3).join('/')}` : path;
}

const ROW_CLASS = { added: 'bg-success-subtle', removed: 'bg-danger-subtle', context: '' } as const;
const MARK = { added: '+', removed: '−', context: ' ' } as const;
const MARK_CLASS = { added: 'text-success', removed: 'text-danger', context: 'text-deepseek-textTertiary' } as const;

/** The change a file-edit tool made, as recorded by the tool after writing. */
export default function FileChangeView({ change }: { change: FileChange }) {
  const { t } = useI18n();
  const rows = change.rows || [];
  return <div className="overflow-hidden rounded-lg border border-deepseek-border font-mono text-[12px]">
    <div className="flex min-w-0 items-center gap-3 border-b border-deepseek-border bg-deepseek-subtle px-3 py-1.5">
      <span className="min-w-0 flex-1 truncate text-deepseek-text" title={change.path}>{shortPath(change.path)}</span>
      {change.added != null && <span className="shrink-0 text-success">+{change.added}</span>}
      {change.removed != null && <span className="shrink-0 text-danger">−{change.removed}</span>}
    </div>
    {change.notice && <p className="px-3 py-2 font-sans text-deepseek-textSecondary">{change.notice}</p>}
    {!change.notice && !rows.length && <p className="px-3 py-2 font-sans text-deepseek-textSecondary">{t('toolPanel.noChanges')}</p>}
    {rows.length > 0 && <div className="max-h-[420px] overflow-auto">
      <table className="w-full border-collapse">
        <tbody>
          {rows.map((row, index) => {
            const previous = rows[index - 1];
            // A jump in line numbers means the next row starts a new hunk.
            const gap = previous && ((row.old_line != null && previous.old_line != null && row.old_line > previous.old_line + 1)
              || (row.new_line != null && previous.new_line != null && row.new_line > previous.new_line + 1));
            return <Fragment key={index}>
              {gap && <tr aria-hidden="true"><td colSpan={4} className="bg-deepseek-subtle px-3 text-center text-deepseek-textTertiary">⋯</td></tr>}
              <tr className={ROW_CLASS[row.kind]}>
                <td className="w-[1%] select-none whitespace-nowrap px-2 text-right text-deepseek-textTertiary">{row.old_line ?? ''}</td>
                <td className="w-[1%] select-none whitespace-nowrap px-2 text-right text-deepseek-textTertiary">{row.new_line ?? ''}</td>
                <td className={`w-[1%] select-none px-1 text-center ${MARK_CLASS[row.kind]}`}>{MARK[row.kind]}</td>
                <td className="whitespace-pre-wrap break-all px-2 text-deepseek-text">{row.text || ' '}</td>
              </tr>
            </Fragment>;
          })}
        </tbody>
      </table>
    </div>}
    {(change.truncated || !!change.format_notes?.length) && <p className="border-t border-deepseek-border px-3 py-1.5 font-sans text-deepseek-textSecondary">
      {[...(change.format_notes || []), ...(change.truncated ? [t('toolPanel.diffTruncated')] : [])].join(' · ')}
    </p>}
  </div>;
}
