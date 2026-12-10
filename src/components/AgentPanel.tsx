import React, { useState, useEffect, useCallback } from 'react';
import AgentLauncher from './AgentLauncher';
import { useI18n } from '../hooks/useI18n';
import { GitBranch, Plus, Trash2, Merge, RefreshCw, X, Loader2, CheckCircle, XCircle, AlertCircle, Monitor, Wifi, WifiOff, Plug } from 'lucide-react';
import {
  createWorktree, listWorktrees, removeWorktree, mergeWorktree, syncWorktrees,
  listAgents, cancelAgent,
  getIdeStatus, startIdeServer, stopIdeServer, getIdeConnections, disconnectIde,
} from '../api';

type WorktreeInfo = {
  id: string;
  path: string;
  branch: string;
  agent_id: string | null;
  status: 'Active' | 'Idle' | 'Merging' | 'Removed';
  created_at: string;
};

type AgentInfo = {
  id: string;
  name: string;
  worktree_id: string;
  task: string;
  status: 'Starting' | 'Running' | 'Completed' | 'Failed' | 'Cancelled';
  model: string;
  created_at: string;
  result: string | null;
};

type IdeConnection = {
  id: string;
  ide_type: 'VSCode' | 'Cursor' | 'JetBrains' | 'Neovim' | 'Unknown';
  status: 'Connected' | 'Disconnected' | 'Reconnecting';
  workspace: string | null;
  connected_at: string;
  last_heartbeat: string;
};

type IdeBridgeStatus = {
  server_running: boolean;
  port: number;
  active_connections: number;
  total_connections: number;
};

const statusColors: Record<string, string> = {
  Active: 'bg-green-500',
  Idle: 'bg-yellow-500',
  Merging: 'bg-blue-500',
  Removed: 'bg-gray-400',
  Starting: 'bg-yellow-500',
  Running: 'bg-green-500',
  Completed: 'bg-blue-500',
  Failed: 'bg-red-500',
  Cancelled: 'bg-gray-400',
  Connected: 'bg-green-500',
  Disconnected: 'bg-red-500',
  Reconnecting: 'bg-yellow-500',
};

export default function AgentPanel({ onClose }: { onClose: () => void }) {
  const { t } = useI18n();
  const [tab, setTab] = useState<'worktrees' | 'agents' | 'ide'>('worktrees');
  const [worktrees, setWorktrees] = useState<WorktreeInfo[]>([]);
  const [agents, setAgents] = useState<AgentInfo[]>([]);
  const [ideStatus, setIdeStatus] = useState<IdeBridgeStatus | null>(null);
  const [ideConnections, setIdeConnections] = useState<IdeConnection[]>([]);
  const [loading, setLoading] = useState(false);
  const [showCreate, setShowCreate] = useState(false);
  const [newAgentName, setNewAgentName] = useState('');
  const [newAgentTask, setNewAgentTask] = useState('');
  const [newAgentBranch, setNewAgentBranch] = useState('');

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const [wtRes, agRes, ideRes, connRes] = await Promise.all([
        listWorktrees(),
        listAgents(),
        getIdeStatus(),
        getIdeConnections(),
      ]);
      if (wtRes.success) setWorktrees(wtRes.worktrees || []);
      if (agRes.success) setAgents(agRes.agents || []);
      if (ideRes.success) setIdeStatus(ideRes.status);
      if (connRes.success) setIdeConnections(connRes.connections || []);
    } catch (_) {}
    setLoading(false);
  }, []);

  useEffect(() => { refresh(); }, [refresh]);

  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [onClose]);

  const handleCreateWorktree = async () => {
    if (!newAgentName.trim()) return;
    try {
      await createWorktree({
        branch_prefix: newAgentBranch || undefined,
        agent_name: newAgentName,
        task: newAgentTask || undefined,
      });
      setShowCreate(false);
      setNewAgentName('');
      setNewAgentTask('');
      setNewAgentBranch('');
      refresh();
    } catch (_) {}
  };

  const handleRemove = async (id: string) => {
    try { await removeWorktree(id); refresh(); } catch (_) {}
  };

  const handleMerge = async (id: string) => {
    try { await mergeWorktree(id); refresh(); } catch (_) {}
  };

  const handleCancelAgent = async (id: string) => {
    try { await cancelAgent(id); refresh(); } catch (_) {}
  };

  const handleIdeToggle = async () => {
    try {
      if (ideStatus?.server_running) {
        await stopIdeServer();
      } else {
        await startIdeServer();
      }
      refresh();
    } catch (_) {}
  };

  const handleIdeDisconnect = async (id: string) => {
    try { await disconnectIde(id); refresh(); } catch (_) {}
  };

  return (
    <div className="fixed inset-0 z-[200] flex items-center justify-center bg-black/40" onClick={onClose}>
      <div className="bg-deepseek-bg border border-deepseek-border rounded-2xl shadow-2xl w-full max-w-2xl max-h-[80vh] flex flex-col overflow-hidden" onClick={e => e.stopPropagation()}>
        <div className="flex items-center justify-between px-6 py-4 border-b border-deepseek-border">
          <h2 className="text-lg font-semibold text-deepseek-text">{t('agentPanels.agent.title')}</h2>
          <button onClick={onClose} aria-label={t('common.close')} className="p-1.5 hover:bg-deepseek-hover rounded-lg transition-colors text-deepseek-textSecondary hover:text-deepseek-text">
            <X size={18} />
          </button>
        </div>

        <div className="flex border-b border-deepseek-border">
          {(['worktrees', 'agents', 'ide'] as const).map(id => (
            <button
              key={id}
              onClick={() => setTab(id)}
              className={`flex-1 px-4 py-2.5 text-[14px] font-medium transition-colors ${tab === id ? 'text-deepseek-text border-b-2 border-accent' : 'text-deepseek-textSecondary hover:text-deepseek-text'}`}
            >
              {t(`agentPanels.agent.tabs.${id}`)}
            </button>
          ))}
        </div>

        <div className="flex-1 overflow-y-auto p-6">
          {tab === 'agents' && <AgentLauncher onOpen={onClose} />}
          {tab === 'worktrees' && (
            <div className="space-y-3">
              <div className="flex items-center justify-between mb-4">
                <span className="text-[13px] text-deepseek-textSecondary">{t('agentPanels.agent.worktreeCount', { count: worktrees.length })}</span>
                <div className="flex gap-2">
                  <button onClick={refresh} className="p-1.5 hover:bg-deepseek-hover rounded-lg text-deepseek-textSecondary hover:text-deepseek-text transition-colors" title={t('mcp.refresh')}>
                    <RefreshCw size={16} className={loading ? 'animate-spin' : ''} />
                  </button>
                  <button onClick={() => syncWorktrees()} className="p-1.5 hover:bg-deepseek-hover rounded-lg text-deepseek-textSecondary hover:text-deepseek-text transition-colors" title={t('agentPanels.agent.syncGit')}>
                    <GitBranch size={16} />
                  </button>
                  <button onClick={() => setShowCreate(true)} className="btn btn-primary gap-1.5 text-[13px]">
                    <Plus size={14} /> {t('agentPanels.agent.newWorktree')}
                  </button>
                </div>
              </div>

              {showCreate && (
                <div className="p-4 bg-deepseek-input border border-deepseek-border rounded-xl space-y-3">
                  <input
                    value={newAgentName}
                    onChange={e => setNewAgentName(e.target.value)}
                    placeholder={t('agentPanels.agent.name')}
                    className="field-control w-full text-[14px]"
                  />
                  <input
                    value={newAgentTask}
                    onChange={e => setNewAgentTask(e.target.value)}
                    placeholder={t('agentPanels.agent.task')}
                    className="field-control w-full text-[14px]"
                  />
                  <input
                    value={newAgentBranch}
                    onChange={e => setNewAgentBranch(e.target.value)}
                    placeholder={t('agentPanels.agent.branch', { prefix: 'agent' })}
                    className="field-control w-full text-[14px]"
                  />
                  <div className="flex justify-end gap-2">
                    <button onClick={() => setShowCreate(false)} className="btn btn-secondary text-[13px]">{t('common.cancel')}</button>
                    <button onClick={handleCreateWorktree} disabled={!newAgentName.trim()} className="btn btn-primary text-[13px]">{t('agentPanels.agent.createWorktree')}</button>
                  </div>
                </div>
              )}

              {worktrees.length === 0 ? (
                <div className="text-center py-8 text-deepseek-textSecondary text-[14px]">
                  {t('agentPanels.agent.noWorktrees')}
                </div>
              ) : worktrees.map(wt => (
                <div key={wt.id} className="p-4 bg-deepseek-input border border-deepseek-border rounded-xl">
                  <div className="flex items-center justify-between mb-2">
                    <div className="flex items-center gap-2">
                      <span className={`w-2 h-2 rounded-full ${statusColors[wt.status] || 'bg-gray-400'}`} />
                      <span className="text-[14px] font-medium text-deepseek-text">{wt.branch}</span>
                    </div>
                    <span className="text-[12px] text-deepseek-textSecondary">{wt.id}</span>
                  </div>
                  <div className="text-[12px] text-deepseek-textSecondary mb-3">{wt.path}</div>
                  <div className="flex gap-2">
                    {wt.status === 'Active' && (
                      <button onClick={() => handleMerge(wt.id)} className="btn btn-secondary gap-1 text-[12px]">
                        <Merge size={12} /> {t('agentPanels.agent.merge')}
                      </button>
                    )}
                    <button onClick={() => handleRemove(wt.id)} className="btn btn-secondary gap-1 text-[12px]">
                      <Trash2 size={12} /> {t('agentPanels.agent.remove')}
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}

          {tab === 'agents' && (
            <div className="space-y-3">
              <div className="flex items-center justify-between mb-4">
                <span className="text-[13px] text-deepseek-textSecondary">{t('agentPanels.agent.agentCount', { count: agents.length })}</span>
                <button onClick={refresh} title={t('mcp.refresh')} className="p-1.5 hover:bg-deepseek-hover rounded-lg text-deepseek-textSecondary hover:text-deepseek-text transition-colors">
                  <RefreshCw size={16} className={loading ? 'animate-spin' : ''} />
                </button>
              </div>

              {agents.length === 0 ? (
                <div className="text-center py-8 text-deepseek-textSecondary text-[14px]">
                  {t('agentPanels.agent.noAgents')}
                </div>
              ) : agents.map(ag => (
                <div key={ag.id} className="p-4 bg-deepseek-input border border-deepseek-border rounded-xl">
                  <div className="flex items-center justify-between mb-2">
                    <div className="flex items-center gap-2">
                      <span className={`w-2 h-2 rounded-full ${statusColors[ag.status] || 'bg-gray-400'}`} />
                      <span className="text-[14px] font-medium text-deepseek-text">{ag.name}</span>
                      <span className="text-[12px] text-deepseek-textSecondary bg-deepseek-hover px-1.5 py-0.5 rounded">{ag.model}</span>
                    </div>
                    <span className="text-[12px] text-deepseek-textSecondary">{ag.id}</span>
                  </div>
                  <div className="text-[13px] text-deepseek-textSecondary mb-2">{ag.task || t('agentPanels.agent.noTask')}</div>
                  {ag.result && (
                    <div className="text-[12px] text-deepseek-text bg-deepseek-bg border border-deepseek-border rounded-lg p-2 mb-2 max-h-24 overflow-y-auto">
                      {ag.result}
                    </div>
                  )}
                  <div className="flex items-center gap-2">
                    {(ag.status === 'Running' || ag.status === 'Starting') && (
                      <button onClick={() => handleCancelAgent(ag.id)} className="btn btn-secondary gap-1 text-[12px]">
                        <XCircle size={12} /> {t('agentPanels.agent.cancel')}
                      </button>
                    )}
                    {ag.status === 'Running' && <Loader2 size={14} className="animate-spin text-green-500" />}
                    {ag.status === 'Completed' && <CheckCircle size={14} className="text-blue-500" />}
                    {ag.status === 'Failed' && <AlertCircle size={14} className="text-red-500" />}
                  </div>
                </div>
              ))}
            </div>
          )}

          {tab === 'ide' && (
            <div className="space-y-4">
              <div className="p-4 bg-deepseek-input border border-deepseek-border rounded-xl">
                <div className="flex items-center justify-between mb-3">
                  <div className="flex items-center gap-2">
                    <Monitor size={18} className="text-deepseek-textSecondary" />
                    <span className="text-[14px] font-medium text-deepseek-text">{t('agentPanels.agent.bridge')}</span>
                  </div>
                  <button
                    onClick={handleIdeToggle}
                    className="btn btn-secondary gap-1.5 text-[13px]"
                  >
                    {ideStatus?.server_running ? <><WifiOff size={14} /> {t('agentPanels.agent.stopServer')}</> : <><Wifi size={14} /> {t('agentPanels.agent.startServer')}</>}
                  </button>
                </div>
                {ideStatus && (
                  <div className="grid grid-cols-3 gap-3 text-center">
                    <div className="p-2 bg-deepseek-bg rounded-lg">
                      <div className="text-[18px] font-semibold text-deepseek-text">{ideStatus.port || '-'}</div>
                      <div className="text-[11px] text-deepseek-textSecondary">{t('agentPanels.agent.port')}</div>
                    </div>
                    <div className="p-2 bg-deepseek-bg rounded-lg">
                      <div className="text-[18px] font-semibold text-deepseek-text">{ideStatus.active_connections}</div>
                      <div className="text-[11px] text-deepseek-textSecondary">{t('settings.activeLabel')}</div>
                    </div>
                    <div className="p-2 bg-deepseek-bg rounded-lg">
                      <div className="text-[18px] font-semibold text-deepseek-text">{ideStatus.total_connections}</div>
                      <div className="text-[11px] text-deepseek-textSecondary">{t('agentPanels.agent.total')}</div>
                    </div>
                  </div>
                )}
              </div>

              <div>
                <div className="flex items-center justify-between mb-3">
                  <span className="text-[13px] text-deepseek-textSecondary">{t('agentPanels.agent.connections')}</span>
                  <button onClick={refresh} title={t('mcp.refresh')} className="p-1.5 hover:bg-deepseek-hover rounded-lg text-deepseek-textSecondary hover:text-deepseek-text transition-colors">
                    <RefreshCw size={14} className={loading ? 'animate-spin' : ''} />
                  </button>
                </div>

                {ideConnections.length === 0 ? (
                  <div className="text-center py-6 text-deepseek-textSecondary text-[14px]">
                    {t(ideStatus?.server_running ? 'agentPanels.agent.waiting' : 'agentPanels.agent.offline')}
                  </div>
                ) : ideConnections.map(conn => (
                  <div key={conn.id} className="p-3 bg-deepseek-input border border-deepseek-border rounded-xl mb-2">
                    <div className="flex items-center justify-between">
                      <div className="flex items-center gap-2">
                        <span className={`w-2 h-2 rounded-full ${statusColors[conn.status] || 'bg-gray-400'}`} />
                        <Plug size={14} className="text-deepseek-textSecondary" />
                        <span className="text-[14px] font-medium text-deepseek-text">{conn.ide_type === 'Unknown' ? t('contextUsage.unknown') : conn.ide_type}</span>
                      </div>
                      <button onClick={() => handleIdeDisconnect(conn.id)} title={t('customize.disconnect')} className="p-1 hover:bg-deepseek-hover rounded text-deepseek-textSecondary hover:text-red-500 transition-colors">
                        <X size={14} />
                      </button>
                    </div>
                    {conn.workspace && (
                      <div className="text-[12px] text-deepseek-textSecondary mt-1 ml-6">{conn.workspace}</div>
                    )}
                  </div>
                ))}
              </div>

              {ideStatus?.server_running && (
                <div className="p-3 bg-blue-50 dark:bg-blue-900/10 border border-blue-200 dark:border-blue-900/30 rounded-xl">
                  <div className="text-[13px] font-medium text-blue-700 dark:text-blue-400 mb-1">{t('agentPanels.agent.extension')}</div>
                  <div className="text-[12px] text-blue-600 dark:text-blue-300">
                    {t('agentPanels.agent.extensionHint', { extension: 'Claude Tauri Bridge' })} <code className="bg-blue-100 dark:bg-blue-900/30 px-1 rounded">127.0.0.1:{ideStatus.port}</code>
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
