import { getErrorMessage } from '../utils/errorHelpers';
import React, { useState, useEffect, useRef, useCallback } from 'react';
import { X, Github, ChevronDown, Link2, Folder, FileText, ChevronLeft, Check, Loader2 } from 'lucide-react';
import { getGithubStatus, getGithubAuthUrl, getGithubRepos, getGithubContents, getGithubTree } from '../api';
import GithubTokenForm from '../features/github/GithubTokenForm';
import { useI18n } from '../hooks/useI18n';

interface Repo {
  id: number;
  name: string;
  full_name: string;
  description?: string;
  private?: boolean;
  html_url?: string;
  language?: string;
  updated_at?: string;
}

interface GhEntry {
  name: string;
  path: string;
  sha: string;
  size: number;
  type: 'file' | 'dir' | 'symlink' | 'submodule';
  download_url?: string | null;
  content?: string;
  encoding?: string;
}

interface TreeEntry {
  path: string;
  type: string; // 'blob' | 'tree'
  size: number;
}

interface SelectedItem {
  key: string;
  repoFullName: string;
  path: string;
  name: string;
  size: number;
  isFolder: boolean;
}

export interface GithubAddPayload {
  repoFullName: string;
  ref: string;
  selections: Array<{ path: string; isFolder: boolean }>;
}

interface Props {
  isOpen: boolean;
  onClose: () => void;
  onConfirm: (payload: GithubAddPayload) => Promise<void> | void;
  currentContextTokens?: number;
  contextLimit?: number;
}

const ACCENT = 'var(--bg-deepseek-accent)';
const REPOS_CACHE_KEY = 'gh_repos_cache_v1';
const TREE_CACHE_PREFIX = 'gh_tree_cache_v1:';
const REPOS_TTL_MS = 60 * 60 * 1000; // 1 hour
const TREE_TTL_MS = 30 * 60 * 1000;  // 30 min

function readCache<T>(key: string, ttl: number): T | null {
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return null;
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed.timestamp !== 'number') return null;
    if (Date.now() - parsed.timestamp > ttl) return null;
    return parsed.data as T;
  } catch {
    return null;
  }
}

function writeCache(key: string, data: any) {
  try {
    localStorage.setItem(key, JSON.stringify({ data, timestamp: Date.now() }));
  } catch {
    // ignore quota errors
  }
}

const AddFromGithubModal: React.FC<Props> = ({ isOpen, onClose, onConfirm, currentContextTokens = 0, contextLimit = 200000 }) => {
  const { t, locale } = useI18n();
  const [connected, setConnected] = useState<boolean | null>(null);
  // Without an OAuth client secret on the Bridge, connect with a token instead.
  const [oauthAvailable, setOauthAvailable] = useState(true);
  const [connectingPoll, setConnectingPoll] = useState(false);
  const [repos, setRepos] = useState<Repo[]>([]);
  const [reposLoading, setReposLoading] = useState(false);
  const [showRepoDropdown, setShowRepoDropdown] = useState(false);
  const [selectedRepo, setSelectedRepo] = useState<Repo | null>(null);

  const [currentPath, setCurrentPath] = useState('');
  const [entries, setEntries] = useState<GhEntry[]>([]);
  const [entriesLoading, setEntriesLoading] = useState(false);
  const [browseError, setBrowseError] = useState<{ key: string; detail?: string } | null>(null);

  const [tree, setTree] = useState<TreeEntry[] | null>(null);
  const [treeLoading, setTreeLoading] = useState(false);

  const [selected, setSelected] = useState<Map<string, SelectedItem>>(new Map());
  const [confirming, setConfirming] = useState(false);
  const [confirmError, setConfirmError] = useState<string | null>(null);

  const [urlInput, setUrlInput] = useState('');
  const [showUrlInput, setShowUrlInput] = useState(false);

  const repoBtnRef = useRef<HTMLButtonElement>(null);

  const reset = () => {
    setSelectedRepo(null);
    setCurrentPath('');
    setEntries([]);
    setTree(null);
    setSelected(new Map());
    setBrowseError(null);
    setConfirmError(null);
    setUrlInput('');
    setShowUrlInput(false);
    setShowRepoDropdown(false);
  };

  useEffect(() => {
    if (!isOpen) return;
    let cancelled = false;
    getGithubStatus().then(data => {
      if (cancelled) return;
      setConnected(!!data?.connected);
      setOauthAvailable(data?.oauthAvailable !== false);
    }).catch(() => {
      if (!cancelled) setConnected(false);
    });
    return () => { cancelled = true; };
  }, [isOpen]);

  useEffect(() => {
    if (!connectingPoll) return;
    const timer = setInterval(() => {
      getGithubStatus().then(data => {
        if (data?.connected) {
          setConnected(true);
          setConnectingPoll(false);
        }
      }).catch(() => { });
    }, 2000);
    return () => clearInterval(timer);
  }, [connectingPoll]);

  useEffect(() => {
    if (!isOpen || !connected) return;
    // Show cached repos immediately (stale-while-revalidate)
    const cached = readCache<Repo[]>(REPOS_CACHE_KEY, REPOS_TTL_MS);
    if (cached && Array.isArray(cached) && cached.length > 0) {
      setRepos(cached);
      setReposLoading(false);
    } else {
      setReposLoading(true);
    }
    // Refresh in background
    getGithubRepos(1).then(data => {
      if (Array.isArray(data)) {
        setRepos(data);
        writeCache(REPOS_CACHE_KEY, data);
      }
    }).catch(() => { }).finally(() => setReposLoading(false));
  }, [isOpen, connected]);

  const loadPath = useCallback(async (repo: Repo, path: string) => {
    setEntriesLoading(true);
    setBrowseError(null);
    try {
      const [owner, repoName] = repo.full_name.split('/');
      const data = await getGithubContents(owner, repoName, path);
      if (Array.isArray(data)) {
        const sorted = [...data].sort((a, b) => {
          if (a.type !== b.type) return a.type === 'dir' ? -1 : 1;
          return a.name.localeCompare(b.name);
        });
        setEntries(sorted);
      } else {
        setEntries([]);
      }
    } catch (e: unknown) {
      setBrowseError({ key: 'insights.add.loadFailed', detail: getErrorMessage(e, '') });
      setEntries([]);
    } finally {
      setEntriesLoading(false);
    }
  }, []);

  const loadTree = useCallback(async (repo: Repo) => {
    const cacheKey = TREE_CACHE_PREFIX + repo.full_name;
    const cached = readCache<TreeEntry[]>(cacheKey, TREE_TTL_MS);
    if (cached && Array.isArray(cached)) {
      setTree(cached);
      setTreeLoading(false);
    } else {
      setTreeLoading(true);
      setTree(null);
    }
    try {
      const [owner, repoName] = repo.full_name.split('/');
      const data = await getGithubTree(owner, repoName);
      const treeArr = data?.tree || [];
      setTree(treeArr);
      writeCache(cacheKey, treeArr);
    } catch {
      if (!cached) setTree([]);
    } finally {
      setTreeLoading(false);
    }
  }, []);

  const handleSelectRepo = (repo: Repo) => {
    setSelectedRepo(repo);
    setShowRepoDropdown(false);
    setCurrentPath('');
    setSelected(new Map());
    loadPath(repo, '');
    loadTree(repo);
  };

  const handleEnterDir = (entry: GhEntry) => {
    if (!selectedRepo) return;
    setCurrentPath(entry.path);
    loadPath(selectedRepo, entry.path);
  };

  const handleGoUp = () => {
    if (!selectedRepo) return;
    const parts = currentPath.split('/').filter(Boolean);
    parts.pop();
    const next = parts.join('/');
    setCurrentPath(next);
    loadPath(selectedRepo, next);
  };

  // Compute size of a folder by summing all blob sizes under its path in the tree
  const getFolderSize = useCallback((path: string): number => {
    if (!tree) return 0;
    const prefix = path ? path + '/' : '';
    let total = 0;
    for (const t of tree) {
      if (t.type === 'blob' && (prefix === '' || t.path.startsWith(prefix))) {
        total += t.size || 0;
      }
    }
    return total;
  }, [tree]);

  const toggleEntry = (entry: GhEntry) => {
    if (!selectedRepo) return;
    const key = `${selectedRepo.full_name}:${entry.path}`;
    const isFolder = entry.type === 'dir';
    setSelected(prev => {
      const next = new Map(prev);
      if (next.has(key)) {
        next.delete(key);
      } else {
        next.set(key, {
          key,
          repoFullName: selectedRepo.full_name,
          path: entry.path,
          name: entry.name,
          size: isFolder ? getFolderSize(entry.path) : (entry.size || 0),
          isFolder,
        });
      }
      return next;
    });
  };

  const handleConnect = async () => {
    try {
      const { url } = await getGithubAuthUrl();
      import('../utils/tauriAPI').then(m => {
        m.tauriAPI.openExternal(url);
      }).catch(() => window.open(url, '_blank'));
      setConnectingPoll(true);
    } catch (e) {
      console.error('GitHub auth error:', e);
    }
  };

  const handleUrlSubmit = async () => {
    const url = urlInput.trim();
    if (!url) return;
    const m = url.match(/github\.com[/:]([^/]+)\/([^/]+?)(?:\.git)?(?:\/(?:tree|blob)\/[^/]+\/(.+))?$/i);
    if (!m) {
      setBrowseError({ key: 'insights.add.invalidUrl' });
      return;
    }
    const [, owner, repoName, innerPath] = m;
    const fullName = `${owner}/${repoName}`;
    const pseudoRepo: Repo = { id: -1, name: repoName, full_name: fullName };
    setSelectedRepo(pseudoRepo);
    setShowUrlInput(false);
    setSelected(new Map());
    setCurrentPath(innerPath || '');
    loadPath(pseudoRepo, innerPath || '');
    loadTree(pseudoRepo);
  };

  const handleConfirm = async () => {
    if (selected.size === 0 || !selectedRepo) return;
    setConfirming(true);
    setConfirmError(null);
    try {
      const selections: Array<{ path: string; isFolder: boolean }> = [];
      for (const item of selected.values()) {
        selections.push({ path: item.path, isFolder: !!item.isFolder });
      }
      if (selections.length === 0) {
        setConfirming(false);
        return;
      }
      await onConfirm({
        repoFullName: selectedRepo.full_name,
        ref: 'main',
        selections,
      });
      reset();
      onClose();
    } catch (e: unknown) {
      console.error('[GitHub Add] failed:', e);
      setConfirmError(getErrorMessage(e, ''));
    } finally {
      setConfirming(false);
    }
  };

  const handleClose = () => {
    reset();
    onClose();
  };

  // Per-row capacity % preview (relative to context limit)
  const getEntryPctLabel = useCallback((entry: GhEntry): string => {
    if (!contextLimit) return '';
    const bytes = entry.type === 'file' ? (entry.size || 0) : getFolderSize(entry.path);
    const tokens = Math.ceil(bytes / 4);
    const pct = (tokens / contextLimit) * 100;
    if (pct < 1) return t('insights.add.underOnePercent');
    return new Intl.NumberFormat(locale, { style: 'percent', minimumFractionDigits: pct < 10 ? 1 : 0, maximumFractionDigits: pct < 10 ? 1 : 0 }).format(pct / 100);
  }, [contextLimit, getFolderSize, locale, t]);

  if (!isOpen) return null;

  const pathParts = currentPath ? currentPath.split('/').filter(Boolean) : [];

  const selectedBytes = Array.from(selected.values()).reduce((sum, f) => sum + (f.size || 0), 0);
  const selectedTokens = Math.ceil(selectedBytes / 4);
  const totalTokens = currentContextTokens + selectedTokens;
  const capacityPctRaw = contextLimit > 0 ? (totalTokens / contextLimit) * 100 : 0;
  const isOverflow = capacityPctRaw > 100;
  const capacityBarPct = Math.min(100, capacityPctRaw);
  const capacityLabel = capacityPctRaw === 0
    ? '0'
    : capacityPctRaw < 1
      ? capacityPctRaw.toLocaleString(locale, { minimumFractionDigits: 1, maximumFractionDigits: 1 })
      : Math.round(capacityPctRaw).toLocaleString(locale);

  return (
    <div
      className="fixed inset-0 z-[200] flex items-center justify-center bg-black/40 backdrop-blur-[2px]"
      onClick={handleClose}
    >
      <div
        className="bg-deepseek-bg border border-deepseek-border rounded-2xl shadow-2xl w-[min(720px,92vw)] h-[min(680px,88vh)] flex flex-col font-sans"
        onClick={e => e.stopPropagation()}
      >
        {/* Header */}
        <div className="flex items-start justify-between px-5 pt-5 pb-3">
          <div>
            <h2 className="text-[15px] font-semibold text-deepseek-text">{t('insights.add.title')}</h2>
            <p className="text-[12px] text-deepseek-textSecondary mt-0.5">
              {t('insights.add.description')}
            </p>
          </div>
          <button
            onClick={handleClose}
            aria-label={t('common.close')}
            className="p-1 text-deepseek-textSecondary hover:text-deepseek-text hover:bg-deepseek-hover rounded-md transition-colors"
          >
            <X size={16} />
          </button>
        </div>

        {/* Repo picker row */}
        <div className="px-5 pb-3 flex items-center gap-2">
          <Github size={18} className="text-deepseek-text flex-shrink-0" />
          <div className="relative">
            <button
              ref={repoBtnRef}
              disabled={!connected}
              onClick={() => setShowRepoDropdown(prev => !prev)}
              className="btn btn-secondary gap-1.5 text-[13px] disabled:opacity-50 min-w-[180px]"
            >
              <span className="truncate">
                {selectedRepo ? selectedRepo.full_name : t('insights.add.selectRepo')}
              </span>
              <ChevronDown size={14} className="text-deepseek-textSecondary ml-auto flex-shrink-0" />
            </button>
            {showRepoDropdown && connected && (
              <div className="absolute left-0 top-full mt-1 w-[300px] bg-deepseek-input border border-deepseek-border rounded-xl shadow-[0_4px_16px_rgba(0,0,0,0.16)] py-1 z-10 max-h-[260px] overflow-y-auto">
                {reposLoading && (
                  <div className="px-4 py-3 text-[12px] text-deepseek-textSecondary flex items-center gap-2">
                    <Loader2 size={12} className="animate-spin" />{t('insights.add.loadingRepos')}
                  </div>
                )}
                {!reposLoading && repos.length === 0 && (
                  <div className="px-4 py-3 text-[12px] text-deepseek-textSecondary">{t('insights.add.noRepos')}</div>
                )}
                {!reposLoading && repos.map(r => (
                  <button
                    key={r.id}
                    onClick={() => handleSelectRepo(r)}
                    className="w-full text-left px-4 py-2 text-[13px] text-deepseek-text hover:bg-deepseek-hover transition-colors truncate flex items-center gap-2"
                  >
                    <span className="text-deepseek-textSecondary">{r.full_name.split('/')[0]} /</span>
                    <span>{r.name}</span>
                  </button>
                ))}
              </div>
            )}
          </div>
          <button
            onClick={() => setShowUrlInput(prev => !prev)}
            title={t('insights.add.pasteUrl')}
            className="p-1.5 text-deepseek-textSecondary hover:text-deepseek-text hover:bg-deepseek-hover rounded-md transition-colors"
          >
            <Link2 size={16} />
          </button>
        </div>

        {showUrlInput && (
          <div className="px-5 pb-3 flex items-center gap-2">
            <input
              type="text"
              placeholder="https://github.com/owner/repo"
              value={urlInput}
              onChange={e => setUrlInput(e.target.value)}
              onKeyDown={e => { if (e.key === 'Enter') handleUrlSubmit(); }}
              className="field-control flex-1 text-[13px]"
            />
            <button
              onClick={handleUrlSubmit}
              className="btn btn-primary text-[12px]"
            >
              {t('insights.add.openRepo')}
            </button>
          </div>
        )}

        {/* Browser area */}
        <div className="mx-5 mb-3 flex-1 min-h-0 border border-deepseek-border rounded-xl bg-deepseek-input overflow-hidden flex flex-col">
          {connected === false && (
            <div className="flex-1 flex flex-col items-center justify-center gap-3 p-6 text-center">
              <Github size={36} className="text-deepseek-textSecondary" />
              <p className="text-[13px] text-deepseek-textSecondary">{t('insights.add.connectHint')}</p>
              {oauthAvailable ? (
                <button
                  onClick={handleConnect}
                  className="btn btn-primary text-[13px]"
                >
                  {connectingPoll ? t('insights.add.waiting') : t('insights.add.connect')}
                </button>
              ) : (
                <GithubTokenForm onConnected={() => setConnected(true)} />
              )}
            </div>
          )}

          {connected && !selectedRepo && (
            <div className="flex-1 flex items-center justify-center px-6 text-center">
              <p className="text-[13px] text-deepseek-textSecondary">
                {t('insights.add.chooseHint')}
              </p>
            </div>
          )}

          {connected && selectedRepo && (
            <>
              <div className="flex items-center gap-1 px-3 py-2 border-b border-deepseek-border text-[12px] text-deepseek-textSecondary flex-shrink-0">
                {currentPath && (
                  <button
                    onClick={handleGoUp}
                    className="p-0.5 hover:text-deepseek-text hover:bg-deepseek-hover rounded"
                    title={t('insights.add.goUp')}
                  >
                    <ChevronLeft size={14} />
                  </button>
                )}
                <span className="truncate">
                  <span className="text-deepseek-text font-medium">{selectedRepo.name}</span>
                  {pathParts.length > 0 && <span> / {pathParts.join(' / ')}</span>}
                </span>
                {treeLoading && <Loader2 size={11} className="animate-spin ml-auto" />}
              </div>
              <div className="flex-1 overflow-y-auto">
                {entriesLoading && (
                  <div className="p-4 text-[12px] text-deepseek-textSecondary flex items-center gap-2">
                    <Loader2 size={12} className="animate-spin" />{t('common.loading')}
                  </div>
                )}
                {browseError && !entriesLoading && (
                  <div className="p-4 text-[12px] text-red-500">{browseError.detail || t(browseError.key)}</div>
                )}
                {!entriesLoading && !browseError && entries.length === 0 && (
                  <div className="p-4 text-[12px] text-deepseek-textSecondary">{t('insights.add.emptyFolder')}</div>
                )}
                {!entriesLoading && entries.map(entry => {
                  const isFile = entry.type === 'file';
                  const key = `${selectedRepo.full_name}:${entry.path}`;
                  const isSelected = selected.has(key);
                  return (
                    <div
                      key={entry.sha || entry.path}
                      className="flex items-center gap-2 px-3 py-1.5 text-[13px] text-deepseek-text hover:bg-deepseek-hover transition-colors"
                    >
                      <div
                        onClick={(e) => { e.stopPropagation(); toggleEntry(entry); }}
                        className={`w-4 h-4 border rounded flex items-center justify-center flex-shrink-0 cursor-pointer ${isSelected ? 'border-transparent' : 'border-deepseek-border'}`}
                        style={isSelected ? { backgroundColor: ACCENT, borderColor: ACCENT } : undefined}
                      >
                        {isSelected && <Check size={10} className="text-white" />}
                      </div>
                      <div
                        onClick={() => { if (!isFile) handleEnterDir(entry); else toggleEntry(entry); }}
                        className="flex items-center gap-2 flex-1 min-w-0 cursor-pointer"
                      >
                        {isFile ? (
                          <FileText size={14} className="text-deepseek-textSecondary flex-shrink-0" />
                        ) : (
                          <Folder size={14} className="flex-shrink-0" style={{ color: isSelected ? ACCENT : undefined }} fill={isSelected ? ACCENT : 'none'} />
                        )}
                        <span className="truncate flex-1">{entry.name}</span>
                        <span className="text-[11px] text-deepseek-textSecondary flex-shrink-0">
                          {isFile ? formatSize(entry.size, locale) : getEntryPctLabel(entry)}
                        </span>
                      </div>
                    </div>
                  );
                })}
              </div>
            </>
          )}

          {connected === null && (
            <div className="flex-1 flex items-center justify-center">
              <Loader2 size={18} className="animate-spin text-deepseek-textSecondary" />
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="px-5 py-3 border-t border-deepseek-border">
          <div className="flex items-center justify-between gap-3 mb-2">
            <div className="flex items-center gap-2 text-[12px] text-deepseek-textSecondary">
              <span>
                {selected.size === 0
                  ? t('insights.add.selectFiles')
                  : t('insights.add.selected', { count: selected.size })}
              </span>
            </div>
            <div className="flex items-center gap-3">
              <span
                className="text-[11px] whitespace-nowrap"
              >
                <span className={isOverflow ? 'text-red-600' : 'text-deepseek-textSecondary'}>
                  {t('insights.add.capacity', { percent: capacityLabel })}
                </span>
              </span>
              <button
                onClick={handleConfirm}
                disabled={selected.size === 0 || confirming}
                className="btn btn-primary text-[12px] disabled:opacity-40 disabled:cursor-not-allowed gap-1.5"
              >
                {confirming && <Loader2 size={12} className="animate-spin" />}
                {t('insights.add.confirm')}
              </button>
            </div>
          </div>
          {/* Progress bar */}
          <div className="h-[6px] w-full rounded-full bg-transparent border border-deepseek-border overflow-hidden">
            <div
              className={`h-full transition-all duration-200 ${isOverflow ? 'bg-red-600' : 'bg-black dark:bg-white'}`}
              style={{ width: `${capacityBarPct}%` }}
            />
          </div>
        </div>
        {confirmError !== null && (
          <div className="px-5 pb-3 text-[12px] text-red-500">{confirmError || t('insights.add.addFailed')}</div>
        )}
      </div>
    </div>
  );
};

function formatSize(n: number, locale: string): string {
  if (!n && n !== 0) return '';
  const power = n < 1024 ? 0 : n < 1024 ** 2 ? 1 : 2;
  const digits = power === 0 ? 0 : 1;
  return new Intl.NumberFormat(locale, {
    style: 'unit', unit: ['byte', 'kilobyte', 'megabyte'][power],
    minimumFractionDigits: digits, maximumFractionDigits: digits,
  }).format(n / 1024 ** power);
}

export default AddFromGithubModal;
