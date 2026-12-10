import { hasNativeDesktop } from '../services/bridgeConnection';

/** Raised for a Desktop command that has no equivalent in the browser or the mobile app. */
export class DesktopOnlyError extends Error {
  constructor(public readonly command: string) {
    super('This feature requires the DeepSeek Code Desktop app.');
    this.name = 'DesktopOnlyError';
  }
}

type Args = Record<string, unknown>;

const scheduledTaskPath = (id: unknown) => `/scheduled-tasks/${encodeURIComponent(String(id))}`;

async function bridgeJson(path: string, method = 'GET', body?: unknown): Promise<unknown> {
  const { request } = await import('../api/client');
  const response = await request(path, { method, body: JSON.stringify(body) });
  return response.json();
}

/**
 * Commands served without the Desktop window: Bridge routes on a dc-server,
 * or browser APIs. Keep each entry's result shape identical to the Tauri command.
 */
const webFallbacks: Record<string, (args: Args) => Promise<unknown>> = {
  peripheral_command: args => bridgeJson('/peripheral', 'POST', { request: args.request }),
  list_scheduled_tasks: () => bridgeJson('/scheduled-tasks'),
  create_scheduled_task: args => bridgeJson('/scheduled-tasks', 'POST', args),
  update_scheduled_task: ({ taskId, ...changes }) => bridgeJson(scheduledTaskPath(taskId), 'PATCH', changes),
  delete_scheduled_task: args => bridgeJson(scheduledTaskPath(args.taskId), 'DELETE'),
  execute_task_now: args => bridgeJson(`${scheduledTaskPath(args.taskId)}/run`, 'POST'),
  get_task_runs: ({ taskId, limit }) => bridgeJson(`${scheduledTaskPath(taskId)}/runs${limit == null ? '' : `?limit=${encodeURIComponent(String(limit))}`}`),
  kb_list: () => bridgeJson('/knowledge'),
  kb_get: args => bridgeJson(`/knowledge/${encodeURIComponent(String(args.id))}`),
  kb_search: args => bridgeJson(`/knowledge/search?q=${encodeURIComponent(String(args.query ?? ''))}`),
  kb_add: args => bridgeJson('/knowledge', 'POST', args.node),
  kb_delete: args => bridgeJson(`/knowledge/${encodeURIComponent(String(args.id))}`, 'DELETE'),
  kb_graph: () => bridgeJson('/knowledge/graph'),
  kb_import: args => bridgeJson('/knowledge/import', 'POST', {
    fileName: String(args.filePath ?? '').split(/[\\/]/).pop(), content: args.content,
  }),
  open_external_url: async args => { window.open(String(args.url), '_blank', 'noopener,noreferrer'); },
};

export function hasWebFallback(command: string): boolean {
  return command in webFallbacks;
}

/**
 * Calls a Desktop (Tauri) command. In a browser or the mobile app it uses the web
 * fallback when one exists and otherwise rejects with `DesktopOnlyError`, so
 * callers can show a clear message instead of failing on a missing Tauri runtime.
 */
export async function invokeDesktop<T = unknown>(
  command: string,
  args?: Args | Uint8Array | ArrayBuffer,
  options?: { headers: Record<string, string> },
): Promise<T> {
  if (hasNativeDesktop()) {
    const { invoke } = await import('@tauri-apps/api/core');
    // Byte payloads cross IPC as raw binary instead of a JSON number array.
    return invoke<T>(command, args as never, options);
  }
  const fallback = webFallbacks[command];
  if (fallback && !(args instanceof Uint8Array) && !(args instanceof ArrayBuffer)) return (await fallback(args ?? {})) as T;
  throw new DesktopOnlyError(command);
}
