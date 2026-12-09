import { request } from './client';

/** MCP management over the Bridge, whose manager the engine runs tools
 * through. Desktop and web clients use the same routes. */
const base = '/mcp/manage';
const json = (body: unknown): RequestInit => ({ body: JSON.stringify(body) });
const path = (id: string) => `${base}/servers/${encodeURIComponent(id)}`;

export interface McpImportReport { imported: string[]; skipped: string[]; preview: boolean; backup: string | null }

export const mcpApi = {
  listServers: async <T>() => (await request(`${base}/servers`)).json() as Promise<T[]>,
  listTools: async <T>() => (await request(`${base}/tools`)).json() as Promise<T[]>,
  getStates: async () => (await request(`${base}/states`)).json() as Promise<Record<string, string>>,
  addServer: async (config: Record<string, unknown>) => { await request(`${base}/servers`, { method: 'POST', ...json(config) }); },
  updateServer: async (id: string, config: Record<string, unknown>) => { await request(path(id), { method: 'PUT', ...json(config) }); },
  removeServer: async (id: string) => { await request(path(id), { method: 'DELETE' }); },
  startServer: async (id: string) => { await request(`${path(id)}/start`, { method: 'POST' }); },
  stopServer: async (id: string) => { await request(`${path(id)}/stop`, { method: 'POST' }); },
  restartServer: async (id: string) => { await request(`${path(id)}/restart`, { method: 'POST' }); },
  setState: async (id: string, state: string) =>
    ((await (await request(`${path(id)}/state`, { method: 'PUT', ...json({ state }) })).json()) as { state: string }).state,
  importLegacy: async (source: string, preview: boolean) =>
    (await request(`${base}/import`, { method: 'POST', ...json({ source, preview }) })).json() as Promise<McpImportReport>,
};
