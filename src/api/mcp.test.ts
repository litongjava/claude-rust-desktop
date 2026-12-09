import { beforeEach, expect, it, vi } from 'vitest';
import { request } from './client';
import { mcpApi } from './mcp';

vi.mock('./client', () => ({ request: vi.fn() }));
beforeEach(() => vi.mocked(request).mockResolvedValue(new Response(JSON.stringify({ state: 'off' }))));

it('sends MCP management to the Bridge routes', async () => {
  await mcpApi.addServer({ id: 'a' });
  expect(request).toHaveBeenLastCalledWith('/mcp/manage/servers', { method: 'POST', body: '{"id":"a"}' });
  await mcpApi.updateServer('my server', { id: 'my server' });
  expect(request).toHaveBeenLastCalledWith('/mcp/manage/servers/my%20server', { method: 'PUT', body: '{"id":"my server"}' });
  await mcpApi.restartServer('a');
  expect(request).toHaveBeenLastCalledWith('/mcp/manage/servers/a/restart', { method: 'POST' });
  expect(await mcpApi.setState('a', 'off')).toBe('off');
  expect(request).toHaveBeenLastCalledWith('/mcp/manage/servers/a/state', { method: 'PUT', body: '{"state":"off"}' });
  await mcpApi.removeServer('a');
  expect(request).toHaveBeenLastCalledWith('/mcp/manage/servers/a', { method: 'DELETE' });
});
