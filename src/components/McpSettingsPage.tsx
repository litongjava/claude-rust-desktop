import McpLegacyImport from './McpLegacyImport';
import React, { useState, useEffect } from 'react';
import { Plus, Play, Square, RotateCw, Trash2, Edit2, ChevronDown, ChevronRight, Wrench, Globe, Server } from 'lucide-react';
import { mcpApi } from '../api/mcp';
import { useI18n } from '../hooks/useI18n';

interface McpServer {
  id: string;
  name: string;
  command: string;
  args: string[];
  env?: Record<string, string>;
  cwd?: string | null;
  enabled: boolean;
  running: boolean;
  pid?: number;
  tools_count: number;
  resources_count: number;
  error?: string;
  transport_type: string;
  url?: string | null;
  headers?: Record<string, string>;
}

/** Transports that connect to a URL instead of starting a command. */
const REMOTE_TRANSPORTS = ['http', 'sse', 'ws'];

/** State choices of the server selector. */
const STATE_OPTIONS = [
  { value: 'off', label: 'mcpPage.stateOff' },
  { value: 'user', label: 'mcpPage.stateUser' },
  { value: 'on-demand', label: 'mcpPage.stateOnDemand' },
  { value: 'user-only', label: 'mcpPage.stateUserOnly' },
];

/** One-line explanation of what the selected state does. */
const STATE_HINTS: Record<string, string> = {
  off: 'mcpPage.hintOff',
  user: 'mcpPage.hintUser',
  'on-demand': 'mcpPage.hintOnDemand',
  'user-only': 'mcpPage.hintUserOnly',
};
const stateName = (value: string) => STATE_OPTIONS.find(option => option.value === value)?.label;

interface McpTool {
  name: string;
  description: string;
  input_schema: any;
  server_name: string;
}

const McpSettingsPage = () => {
  const { t } = useI18n();
  const [servers, setServers] = useState<McpServer[]>([]);
  const [states, setStates] = useState<Record<string, string>>({});
  const [tools, setTools] = useState<McpTool[]>([]);
  const [loading, setLoading] = useState(true);
  const [showAddForm, setShowAddForm] = useState(false);
  const [editingServer, setEditingServer] = useState<string | null>(null);
  const [expandedTools, setExpandedTools] = useState<Set<string>>(new Set());
  const [formData, setFormData] = useState({
    name: '',
    command: '',
    cwd: '',
    args: '',
    env: '',
    transport_type: 'stdio',
    url: '',
    headers: '',
  });
  const [msg, setMsg] = useState('');
  const [serverError, setServerError] = useState('');
  const [toolsError, setToolsError] = useState('');
  const [msgType, setMsgType] = useState<'success' | 'error'>('success');

  useEffect(() => {
    loadServers();
    loadTools();
    loadStates();
  }, []);

  const loadServers = async () => {
    try {
      setServerError('');
      const result = await mcpApi.listServers<McpServer>();

      setServers(result);
    } catch (e: unknown) {
      console.error('[MCP] Failed to load MCP servers:', e);
      setServerError(t('mcpPage.loadServersFailed', { error: String(e) }));
    } finally {
      setLoading(false);
    }
  };

  const loadTools = async () => {
    try {
      setToolsError('');
      const result = await mcpApi.listTools<McpTool>();
      setTools(result);
    } catch (e: unknown) {
      setTools([]);
      setToolsError(t('mcpPage.loadToolsFailed', { error: String(e) }));
    }
  };

  const loadStates = async () => {
    try {
      const result = await mcpApi.getStates();
      setStates(result ?? {});
    } catch (e: unknown) {
      console.error('[MCP] Failed to load MCP states:', e);
    }
  };

  const refresh = async () => {
    await Promise.all([loadServers(), loadTools(), loadStates()]);
  };

  const showMessage = (message: string, type: 'success' | 'error' = 'success') => {
    setMsg(message);
    setMsgType(type);
  };

  const handleStart = async (id: string) => {
    try {
      await mcpApi.startServer(id);
      showMessage(t('mcpPage.started'));
      await refresh();
    } catch (e: unknown) {
      showMessage(t('mcpPage.startFailed', { error: String(e) }), 'error');
    }
  };

  const handleStop = async (id: string) => {
    try {
      await mcpApi.stopServer(id);
      showMessage(t('mcpPage.stopped'));
      await refresh();
    } catch (e: unknown) {
      showMessage(t('mcpPage.stopFailed', { error: String(e) }), 'error');
    }
  };

  const handleRestart = async (id: string) => {
    try {
      await mcpApi.restartServer(id);
      showMessage(t('mcpPage.restarted'));
      await refresh();
    } catch (e: unknown) {
      showMessage(t('mcpPage.restartFailed', { error: String(e) }), 'error');
    }
  };

  const handleStateChange = async (id: string, state: string) => {
    try {
      const label = await mcpApi.setState(id, state);
      showMessage(t('mcpPage.stateSet', { state: stateName(label) ? t(stateName(label)!) : label }));
      await refresh();
    } catch (e: unknown) {
      showMessage(t('mcpPage.stateFailed', { error: String(e) }), 'error');
    }
  };

  const handleDelete = async (id: string) => {
    if (!confirm(t('mcpPage.confirmRemove'))) return;
    try {
      await mcpApi.removeServer(id);
      showMessage(t('mcpPage.removed'));
      await refresh();
    } catch (e: unknown) {
      showMessage(t('mcpPage.removeFailed', { error: String(e) }), 'error');
    }
  };

  const handleEdit = (server: McpServer) => {
    setEditingServer(server.id);
    setFormData({
      name: server.name,
      command: server.command,
      cwd: server.cwd || '',
      args: JSON.stringify(server.args),
      env: server.env ? JSON.stringify(server.env, null, 2) : '',
      transport_type: server.transport_type,
      url: server.url || '',
      headers: server.headers && Object.keys(server.headers).length ? JSON.stringify(server.headers, null, 2) : '',
    });
    setShowAddForm(true);
  };

  const handleSubmit = async () => {
    const remote = REMOTE_TRANSPORTS.includes(formData.transport_type);
    if (!formData.name || (remote ? !formData.url.trim() : !formData.command)) {
      showMessage(remote ? t('mcpPage.nameUrlRequired') : t('mcpPage.nameCommandRequired'), 'error');
      return;
    }

    try {
      const argumentText = formData.args.trim();
      const args = remote ? [] : argumentText.startsWith('[') ? JSON.parse(argumentText) : argumentText ? argumentText.split(/\s+/) : [];
      if (!Array.isArray(args) || !args.every(arg => typeof arg === 'string')) {
        throw new Error(t('mcpPage.argsInvalid'));
      }
      const env = formData.env ? JSON.parse(formData.env) : {};
      if (!env || typeof env !== 'object' || Array.isArray(env) || !Object.values(env).every(value => typeof value === 'string')) {
        throw new Error(t('mcpPage.envInvalid'));
      }
      const headers = remote && formData.headers.trim() ? JSON.parse(formData.headers) : {};
      if (!headers || typeof headers !== 'object' || Array.isArray(headers) || !Object.values(headers).every(value => typeof value === 'string')) {
        throw new Error(t('mcpPage.headersInvalid'));
      }
      // The engine reads the reference CLI's `type`, `url` and `headers` keys.
      const connection = remote
        ? { command: '', cwd: null, args, type: formData.transport_type, url: formData.url.trim(), headers }
        : { command: formData.command, cwd: formData.cwd || null, args, type: 'stdio' };

      if (editingServer) {
        await mcpApi.updateServer(editingServer, {
          id: editingServer,
          name: formData.name,
          ...connection,
          env,
          enabled: servers.find(server => server.id === editingServer)?.enabled ?? true,
        });
        showMessage(t('mcpPage.updated'));
      } else {
        await mcpApi.addServer({
          id: formData.name.toLowerCase().replace(/[^a-z0-9-]/g, '-'),
          name: formData.name,
          ...connection,
          env,
          enabled: true,
        });
        showMessage(t('mcpPage.added'));
      }

      setShowAddForm(false);
      setEditingServer(null);
      resetForm();
      await refresh();
    } catch (e: unknown) {
      showMessage(t('mcpPage.saveFailed', { error: String(e) }), 'error');
    }
  };

  const resetForm = () => {
    setFormData({ name: '', command: '', cwd: '', args: '', env: '', transport_type: 'stdio', url: '', headers: '' });
  };

  const toggleToolExpansion = (serverName: string) => {
    const newExpanded = new Set(expandedTools);
    if (newExpanded.has(serverName)) {
      newExpanded.delete(serverName);
    } else {
      newExpanded.add(serverName);
    }
    setExpandedTools(newExpanded);
  };

  const groupedTools = tools.reduce((acc, tool) => {
    if (!acc[tool.server_name]) {
      acc[tool.server_name] = [];
    }
    acc[tool.server_name].push(tool);
    return acc;
  }, {} as Record<string, McpTool[]>);

  // The state shown for a server, with the same fallback the backend uses.
  const shownState = (server: McpServer) => states[server.id] ?? (server.enabled ? 'user' : 'off');

  if (loading) {
    return <div className="text-[14px] text-deepseek-textSecondary py-8">{t('mcpPage.loading')}</div>;
  }

  return (
    <div className="space-y-6">
      <McpLegacyImport onImported={refresh} />
      <div className="flex items-center justify-between">
        <h3 className="text-[18px] font-medium text-deepseek-text">{t('mcpPage.title')}</h3>
        <button
          onClick={() => {
            resetForm();
            setEditingServer(null);
            setShowAddForm(true);
          }}
          className="flex items-center gap-1.5 px-3 py-1.5 bg-accent text-white rounded-lg text-[14px] hover:opacity-90 transition-opacity"
        >
          <Plus size={16} />
          {t('mcpPage.addServer')}
        </button>
      </div>

      {(serverError || toolsError) && <div role="alert" className="px-3 py-2 rounded-lg text-[14px] bg-danger-subtle text-danger">
        {serverError && <p>{serverError}</p>}
        {toolsError && <p>{toolsError}</p>}
        <button onClick={refresh} className="mt-2 underline">{t('mcpPage.retry')}</button>
      </div>}
      {msg && (
        <div role={msgType === 'error' ? 'alert' : 'status'} className={`px-3 py-2 rounded-lg text-[14px] ${
          msgType === 'success' ? 'bg-success-subtle text-success' : 'bg-danger-subtle text-danger'
        }`}>
          {msg}
        </div>
      )}

      {/* Add/Edit Form */}
      {showAddForm && (
        <div className="border border-deepseek-border rounded-xl p-4 space-y-4 bg-deepseek-hover">
          <h4 className="text-[16px] font-medium text-deepseek-text">
            {editingServer ? t('mcpPage.editServer') : t('mcpPage.addMcpServer')}
          </h4>
          
          <div>
            <label className="block text-[13px] text-deepseek-textSecondary mb-1">{t('mcpPage.name')}</label>
            <input
              type="text"
              value={formData.name}
              onChange={(e) => setFormData({ ...formData, name: e.target.value })}
              className="field-control"
              placeholder="my-mcp-server"
            />
          </div>

          <div>
            <label htmlFor="mcp-transport" className="block text-[13px] text-deepseek-textSecondary mb-1">{t('mcpPage.transport')}</label>
            <select
              id="mcp-transport"
              value={formData.transport_type}
              onChange={(e) => setFormData({ ...formData, transport_type: e.target.value })}
              className="field-control"
            >
              <option value="stdio">stdio</option>
              <option value="http">HTTP (Streamable HTTP)</option>
              <option value="sse">SSE</option>
              <option value="ws">WebSocket</option>
            </select>
          </div>

          {REMOTE_TRANSPORTS.includes(formData.transport_type) ? (<>
          <div>
            <label htmlFor="mcp-url" className="block text-[13px] text-deepseek-textSecondary mb-1">URL</label>
            <input
              id="mcp-url"
              type="text"
              value={formData.url}
              onChange={(e) => setFormData({ ...formData, url: e.target.value })}
              className="field-control"
              placeholder={formData.transport_type === 'ws' ? 'wss://mcp.example.com/ws' : 'https://mcp.example.com/mcp'}
            />
          </div>

          <div>
            <label htmlFor="mcp-headers" className="block text-[13px] text-deepseek-textSecondary mb-1">{t('mcpPage.headers')}</label>
            <textarea
              id="mcp-headers"
              value={formData.headers}
              onChange={(e) => setFormData({ ...formData, headers: e.target.value })}
              className="field-control font-mono"
              rows={3}
              placeholder='{"Authorization": "Bearer your-token"}'
            />
          </div>
          </>) : (<>
          <div>
            <label className="block text-[13px] text-deepseek-textSecondary mb-1">{t('mcpPage.command')}</label>
            <input
              type="text"
              value={formData.command}
              onChange={(e) => setFormData({ ...formData, command: e.target.value })}
              className="field-control"
              placeholder="npx"
            />
          </div>

          <div>
            <label className="block text-[13px] text-deepseek-textSecondary mb-1">{t('mcpPage.cwd')}</label>
            <input aria-label={t('mcpPage.cwd')} placeholder={t('mcpPage.cwdPlaceholder')} value={formData.cwd} onChange={e => setFormData({ ...formData, cwd: e.target.value })} className="w-full rounded border p-2" />
          </div>

          <div>
            <label className="block text-[13px] text-deepseek-textSecondary mb-1">{t('mcpPage.args')}</label>
            <input
              type="text"
              value={formData.args}
              onChange={(e) => setFormData({ ...formData, args: e.target.value })}
              className="field-control"
              placeholder="-y @modelcontextprotocol/server-filesystem /path"
            />
          </div>

          <div>
            <label className="block text-[13px] text-deepseek-textSecondary mb-1">{t('mcpPage.env')}</label>
            <textarea
              value={formData.env}
              onChange={(e) => setFormData({ ...formData, env: e.target.value })}
              className="field-control font-mono"
              rows={3}
              placeholder='{"API_KEY": "your-key"}'
            />
          </div>
          </>)}

          <div className="flex gap-2">
            <button
              onClick={handleSubmit}
              className="px-4 py-2 bg-accent text-white rounded-lg text-[14px] hover:opacity-90 transition-opacity"
            >
              {editingServer ? t('mcpPage.update') : t('mcpPage.add')}
            </button>
            <button
              onClick={() => {
                setShowAddForm(false);
                setEditingServer(null);
                resetForm();
              }}
              className="px-4 py-2 border border-deepseek-border text-deepseek-textSecondary rounded-lg text-[14px] hover:bg-deepseek-hover transition-colors"
            >
              {t('mcpPage.cancel')}
            </button>
          </div>
        </div>
      )}

      {/* Server List */}
      <div className="space-y-3">
        {servers.length === 0 ? (!serverError && (
          <div className="text-center py-12 text-deepseek-textSecondary text-[14px]">
            <Server size={48} className="mx-auto mb-3 opacity-40" />
            <p>{t('mcpPage.empty')}</p>
            <p className="text-[12px] mt-1">{t('mcpPage.emptyHint')}</p>
          </div>
        )) : (
          servers.map((server) => (
            <div
              key={server.id}
              className={`border rounded-xl p-4 transition-colors ${
                server.enabled ? 'border-deepseek-border' : 'border-deepseek-border opacity-60'
              }`}
            >
              <div className="flex items-center justify-between">
                <div className="flex items-center gap-3">
                  <div className={`w-2.5 h-2.5 rounded-full ${
                    server.running ? 'bg-success' : server.enabled ? 'bg-deepseek-textSecondary' : 'bg-deepseek-border'
                  }`} />
                  <div>
                    <h4 className="text-[15px] font-medium text-deepseek-text">{server.name}</h4>
                    <p className="text-[12px] text-deepseek-textSecondary font-mono mt-0.5">
                      {server.url ? `${server.transport_type} ${server.url}` : `${server.command} ${(server.args || []).join(' ')}`}
                    </p>
                  </div>
                </div>

                <div className="flex items-center gap-1.5">
                  <span className="whitespace-nowrap text-[12px] text-deepseek-textSecondary mr-2">
                    {t('mcpPage.toolCount', { n: server.tools_count })}
                    {server.resources_count > 0 && `, ${server.resources_count} resources`}
                  </span>

                  {server.running ? (
                    <button
                      onClick={() => handleStop(server.id)}
                      className="p-1.5 hover:bg-danger-subtle rounded-lg transition-colors text-danger"
                      title={t('mcpPage.stop')}
                    >
                      <Square size={16} />
                    </button>
                  ) : (
                    <button
                      onClick={() => handleStart(server.id)}
                      disabled={!server.enabled}
                      className="p-1.5 hover:bg-success-subtle rounded-lg transition-colors text-success disabled:opacity-30"
                      title={t('mcpPage.start')}
                    >
                      <Play size={16} />
                    </button>
                  )}

                  {server.running && (
                    <button
                      onClick={() => handleRestart(server.id)}
                      className="p-1.5 hover:bg-blue-50 rounded-lg transition-colors text-blue-500"
                      title={t('mcpPage.restart')}
                    >
                      <RotateCw size={16} />
                    </button>
                  )}

                  <button
                    onClick={() => handleEdit(server)}
                    className="p-1.5 hover:bg-deepseek-hover rounded-lg transition-colors text-deepseek-textSecondary"
                    title={t('mcpPage.edit')}
                  >
                    <Edit2 size={14} />
                  </button>

                  <button
                    onClick={() => handleDelete(server.id)}
                    className="p-1.5 hover:bg-danger-subtle rounded-lg transition-colors text-danger"
                    title={t('mcpPage.delete')}
                  >
                    <Trash2 size={14} />
                  </button>

                  <div className="ml-2 flex flex-col items-end">
                    <select
                      aria-label={t('mcpPage.stateLabel', { name: server.name })}
                      value={shownState(server)}
                      onChange={(e) => handleStateChange(server.id, e.target.value)}
                      className="px-2 py-1 border border-deepseek-border rounded-lg text-[12px] bg-deepseek-input focus:outline-none focus:ring-2 focus:ring-accent/30"
                    >
                      {STATE_OPTIONS.map((option) => (
                        <option key={option.value} value={option.value}>{t(option.label)}</option>
                      ))}
                    </select>
                    <p className="text-[11px] text-deepseek-textSecondary mt-1">
                      {t(STATE_HINTS[shownState(server)])}
                    </p>
                  </div>
                </div>
              </div>

              {server.error && (
                <div className="mt-2 px-3 py-1.5 bg-danger-subtle text-danger rounded-lg text-[12px]">
                  Error: {server.error}
                </div>
              )}
            </div>
          ))
        )}
      </div>

      {/* Tools Section */}
      {tools.length > 0 && (
        <div className="border-t border-deepseek-border pt-6">
          <h3 className="text-[18px] font-medium text-deepseek-text mb-4 flex items-center gap-2">
            <Wrench size={20} />
            {t('mcpPage.availableTools', { n: tools.length })}
          </h3>

          <div className="space-y-4">
            {Object.entries(groupedTools).map(([serverName, serverTools]) => (
              <div key={serverName} className="border border-deepseek-border rounded-xl overflow-hidden">
                <button
                  onClick={() => toggleToolExpansion(serverName)}
                  className="w-full flex items-center justify-between px-4 py-3 bg-deepseek-hover hover:bg-deepseek-hover transition-colors"
                >
                  <div className="flex items-center gap-2">
                    {expandedTools.has(serverName) ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
                    <span className="text-[14px] font-medium text-deepseek-text">{serverName}</span>
                    <span className="text-[12px] text-deepseek-textSecondary">{t('mcpPage.toolCount', { n: serverTools.length })}</span>
                  </div>
                </button>

                {expandedTools.has(serverName) && (
                  <div className="divide-y divide-deepseek-border">
                    {serverTools.map((tool) => (
                      <div key={tool.name} className="px-4 py-3">
                        <h5 className="text-[14px] font-mono text-deepseek-text">{tool.name}</h5>
                        {tool.description && (
                          <p className="text-[13px] text-deepseek-textSecondary mt-1">{tool.description}</p>
                        )}
                      </div>
                    ))}
                  </div>
                )}
              </div>
            ))}
          </div>
        </div>
      )}

      {/* Quick Add Templates */}
      {!showAddForm && servers.length === 0 && (
        <div className="border border-deepseek-border rounded-xl p-4">
          <h4 className="text-[14px] font-medium text-deepseek-text mb-3">{t('mcpPage.templates')}</h4>
          <div className="grid grid-cols-1 gap-2">
            {[
              { name: 'Filesystem', command: 'npx', args: '-y @modelcontextprotocol/server-filesystem .' },
              { name: 'GitHub', command: 'npx', args: '-y @modelcontextprotocol/server-github' },
              { name: 'PostgreSQL', command: 'npx', args: '-y @modelcontextprotocol/server-postgres postgresql://localhost/mydb' },
              { name: 'Puppeteer', command: 'npx', args: '-y @modelcontextprotocol/server-puppeteer' },
            ].map((template) => (
              <button
                key={template.name}
                onClick={() => {
                  setFormData({
                    name: template.name.toLowerCase(),
                    command: template.command,
                    cwd: '',
                    args: template.args,
                    env: '',
                    transport_type: 'stdio',
                    url: '',
                    headers: '',
                  });
                  setShowAddForm(true);
                }}
                className="flex items-center gap-3 px-3 py-2.5 border border-deepseek-border rounded-lg hover:bg-deepseek-hover transition-colors text-left"
              >
                <Globe size={16} className="text-deepseek-textSecondary" />
                <div>
                  <span className="text-[14px] font-medium text-deepseek-text">{template.name}</span>
                  <p className="text-[12px] text-deepseek-textSecondary font-mono">{template.command} {template.args}</p>
                </div>
              </button>
            ))}
          </div>
        </div>
      )}
    </div>
  );
};

export default McpSettingsPage;
