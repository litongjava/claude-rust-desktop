import React, { useState, useEffect, useCallback } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { useI18n } from '../hooks/useI18n';
import { Search, Star, GitFork, ExternalLink, TrendingUp, Bookmark, Plus, X, RefreshCw, Loader2, Globe, Lock, User, Bell, Zap, Database, Puzzle, Cpu, Share2, Layers, ArrowRight, Download, Code } from 'lucide-react';

interface GitHubRepo {
  id: number; name: string; full_name: string; description: string;
  html_url: string; stars: number; forks: number; language: string;
  topics: string[]; license: string | null; updated_at: string;
}

interface FusionDirection { pattern: string; icon: string; difficulty: number; }

const FUSION_DIRECTIONS: FusionDirection[] = [
  { pattern: 'plugin-system', icon: '🧩', difficulty: 6 },
  { pattern: 'pipeline-integration', icon: '🔗', difficulty: 4 },
  { pattern: 'micro-frontend', icon: '🧱', difficulty: 7 },
  { pattern: 'api-gateway', icon: '🚪', difficulty: 5 },
  { pattern: 'data-pipeline', icon: '📊', difficulty: 5 },
  { pattern: 'mcp-server', icon: '🤖', difficulty: 3 },
  { pattern: 'cross-platform', icon: '🔄', difficulty: 6 },
  { pattern: 'template-generation', icon: '🏗️', difficulty: 2 },
];

type TabType = 'trending' | 'search' | 'myrepos' | 'watch' | 'fusion';

const trendingLangs = ['', 'TypeScript', 'Python', 'Rust', 'Go', 'JavaScript', 'Swift', 'Kotlin'];

const GitHubHubPanel: React.FC<{ onClose: () => void }> = ({ onClose }) => {
  const { t } = useI18n();
  const [tab, setTab] = useState<TabType>('trending');
  const [repos, setRepos] = useState<GitHubRepo[]>([]);
  const [loading, setLoading] = useState(false);
  const [since, setSince] = useState('daily');
  const [lang, setLang] = useState('');
  const [searchQuery, setSearchQuery] = useState('');
  const [token, setToken] = useState<string | null>(null);
  const [watched, setWatched] = useState<string[]>([]);
  const [selectedRepos, setSelectedRepos] = useState<Set<string>>(new Set());
  const [fusionResults, setFusionResults] = useState<any[] | null>(null);
  const [oauthUrl, setOauthUrl] = useState('');

  useEffect(() => { loadTrending(); }, [since, lang]);

  const loadTrending = useCallback(async () => {
    setLoading(true);
    try {
      const r = await invoke<GitHubRepo[]>('gh_trending', { since, language: lang || null });
      setRepos(r);
    } catch (e) { console.error(e); }
    setLoading(false);
  }, [since, lang]);

  const handleSearch = async () => {
    if (!searchQuery.trim()) return;
    setLoading(true);
    try {
      const r = await invoke<GitHubRepo[]>('gh_search', { query: searchQuery });
      setRepos(r);
      setTab('search');
    } catch (e) { console.error(e); }
    setLoading(false);
  };

  const loadMyRepos = async () => {
    setLoading(true);
    try {
      const r = await invoke<GitHubRepo[]>('gh_user_repos');
      setRepos(r);
    } catch (e: any) {
      if (e.includes('Not authenticated')) {
        const url = await invoke<string>('gh_oauth_url', { stateParam: `state_${Date.now()}` });
        setOauthUrl(url);
      }
    }
    setLoading(false);
  };

  const handleWatch = async (fullName: string) => {
    try { await invoke('gh_watch', { fullName }); setWatched(prev => [...prev, fullName]); } catch {}
  };

  const toggleSelectRepo = (name: string) => {
    setSelectedRepos(prev => {
      const next = new Set(prev);
      next.has(name) ? next.delete(name) : next.add(name);
      return next;
    });
  };

  const analyzeFusion = () => {
    const selected = repos.filter(r => selectedRepos.has(r.full_name));
    if (selected.length < 2) return;
    const results: any[] = [];
    for (let i = 0; i < selected.length; i++) {
      for (let j = i + 1; j < selected.length; j++) {
        const a = selected[i], b = selected[j];
        const commonTechs = [a.language, b.language].filter(Boolean);
        if (a.language && b.language && a.language === b.language) {
          for (const dir of FUSION_DIRECTIONS) {
            results.push({
              projects: [a.full_name, b.full_name],
              direction: dir,
              score: Math.max(1, 10 - dir.difficulty),
            });
          }
        }
      }
    }
    setFusionResults(results.sort((x, y) => y.score - x.score));
    setTab('fusion');
  };

  const renderRepoCard = (repo: GitHubRepo) => (
    <div key={repo.id} className="flex items-start gap-3 px-3 py-2.5 border-b border-deepseek-border/30 hover:bg-deepseek-hover/40 transition-colors group">
      <div className="flex-1 min-w-0">
        <div className="flex items-center gap-2">
          <span className="text-[12px] font-semibold text-deepseek-text truncate">{repo.full_name}</span>
          {repo.language && <span className="text-[9px] px-1.5 py-0.5 rounded-full bg-blue-500/10 text-blue-400 shrink-0">{repo.language}</span>}
        </div>
        <div className="text-[11px] text-deepseek-textSecondary/70 mt-0.5 line-clamp-2">{repo.description || '—'}</div>
        <div className="flex items-center gap-3 mt-1.5 text-[10px] text-deepseek-textSecondary">
          <span className="flex items-center gap-0.5"><Star size={10} />{repo.stars}</span>
          <span className="flex items-center gap-0.5"><GitFork size={10} />{repo.forks}</span>
          {repo.topics?.slice(0, 3).map(t => <span key={t} className="px-1 py-0.5 rounded bg-deepseek-hover text-[9px]">#{t}</span>)}
        </div>
      </div>
      <div className="flex items-center gap-1 shrink-0 opacity-0 group-hover:opacity-100 transition-opacity">
        <button aria-label={t('insights.hub.open', { name: repo.full_name })} onClick={() => window.open(repo.html_url, '_blank')} className="p-1.5 rounded hover:bg-deepseek-hover text-deepseek-textSecondary"><ExternalLink size={12} /></button>
        {tab !== 'fusion' && <label className="p-1.5 rounded hover:bg-deepseek-hover cursor-pointer"><input type="checkbox" aria-label={t('insights.hub.select', { name: repo.full_name })} checked={selectedRepos.has(repo.full_name)} onChange={() => toggleSelectRepo(repo.full_name)} className="w-3 h-3" /></label>}
        <button aria-label={t('insights.hub.watch', { name: repo.full_name })} onClick={() => handleWatch(repo.full_name)} className="p-1.5 rounded hover:bg-deepseek-hover text-deepseek-textSecondary"><Bell size={12} /></button>
      </div>
    </div>
  );

  return (
    <div className="h-full flex flex-col bg-deepseek-bg">
      {/* Header */}
      <div className="flex items-center justify-between px-4 py-2.5 border-b border-deepseek-border shrink-0">
        <div className="flex items-center gap-2">
          <Globe size={16} className="text-blue-400" />
          <span className="text-[13px] font-semibold text-deepseek-text">{t('insights.hub.title')}</span>
        </div>
        <div className="flex items-center gap-1">
          {oauthUrl && <a href={oauthUrl} target="_blank" className="text-[11px] text-blue-400 hover:underline flex items-center gap-1"><Lock size={10} />{t('insights.hub.authorize')}</a>}
          <button onClick={onClose} aria-label={t('common.close')} className="p-1 rounded hover:bg-deepseek-hover text-deepseek-textSecondary"><X size={14} /></button>
        </div>
      </div>

      {/* Tabs */}
      <div className="flex border-b border-deepseek-border overflow-x-auto" style={{ scrollbarWidth: 'thin' }}>
        {[
          { id: 'trending' as const, label: 'insights.hub.trending', icon: TrendingUp },
          { id: 'search' as const, label: 'common.search', icon: Search },
          { id: 'myrepos' as const, label: 'insights.hub.myRepos', icon: User },
          { id: 'watch' as const, label: 'insights.hub.watched', icon: Bell },
          { id: 'fusion' as const, label: 'insights.hub.integrations', icon: Puzzle },
        ].map(item => (
          <button key={item.id} onClick={() => setTab(item.id)}
            className={`flex items-center gap-1 px-3 py-2 text-[11px] font-medium transition-colors shrink-0 ${tab === item.id ? 'text-blue-400 border-b-2 border-blue-400' : 'text-deepseek-textSecondary hover:text-deepseek-text'}`}>
            <item.icon size={13} />{t(item.label)}
          </button>
        ))}
      </div>

      {/* Content */}
      <div className="flex-1 overflow-y-auto">
        {tab === 'trending' && (
          <>
            <div className="flex items-center gap-2 px-3 py-2 border-b border-deepseek-border/30">
              <select value={since} onChange={e => setSince(e.target.value)} className="text-[11px] bg-deepseek-hover text-deepseek-text px-2 py-1 rounded outline-none">
                <option value="daily">{t('customize.today')}</option><option value="weekly">{t('insights.hub.week')}</option><option value="monthly">{t('insights.hub.month')}</option>
              </select>
              <select value={lang} onChange={e => setLang(e.target.value)} className="text-[11px] bg-deepseek-hover text-deepseek-text px-2 py-1 rounded outline-none">
                <option value="">{t('insights.hub.allLanguages')}</option>{trendingLangs.filter(Boolean).map(l => <option key={l} value={l}>{l}</option>)}
              </select>
              <button onClick={loadTrending} aria-label={t('customize.refresh')} className="p-1 ml-auto text-deepseek-textSecondary hover:text-deepseek-text"><RefreshCw size={12} /></button>
            </div>
            {loading ? <div className="flex items-center justify-center py-8"><Loader2 size={16} className="animate-spin text-blue-400" /></div>
            : repos.map(renderRepoCard)}
          </>
        )}

        {tab === 'search' && (
          <>
            <div className="flex items-center gap-2 px-3 py-2 border-b border-deepseek-border/30">
              <div className="flex-1 flex items-center gap-2 bg-deepseek-hover rounded-lg px-2.5 py-1.5">
                <Search size={12} className="text-deepseek-textSecondary" />
                <input value={searchQuery} onChange={e => setSearchQuery(e.target.value)} onKeyDown={e => e.key === 'Enter' && handleSearch()}
                  placeholder={t('insights.hub.searchRepos')} className="field-control flex-1 text-[12px]" />
              </div>
              <button onClick={handleSearch} className="btn btn-primary text-[11px]">{t('common.search')}</button>
            </div>
            {repos.length > 0 && <div className="text-[10px] text-deepseek-textSecondary px-3 py-1">{t('insights.hub.results', { count: repos.length })}</div>}
            {repos.map(renderRepoCard)}
          </>
        )}

        {tab === 'myrepos' && (
          <div className="p-4">
            {oauthUrl ? (
              <div className="flex flex-col items-center gap-3 py-8 text-center">
                <Lock size={32} className="text-deepseek-textSecondary/30" />
                <p className="text-[13px] text-deepseek-textSecondary">{t('insights.hub.authRequired')}</p>
                <a href={oauthUrl} target="_blank"
                  className="btn btn-primary text-[12px] gap-2">
                  <Globe size={14} />{t('insights.hub.authBrowser')}
                </a>
                <p className="text-[10px] text-deepseek-textSecondary/50">{t('insights.hub.authHint')}</p>
              </div>
            ) : (
              <button onClick={loadMyRepos} className="btn btn-secondary w-full text-[12px] gap-2">
                <RefreshCw size={12} />{t('insights.hub.loadRepos')}
              </button>
            )}
          </div>
        )}

        {tab === 'watch' && (
          <div className="p-4 text-center text-[12px] text-deepseek-textSecondary">
            {watched.length === 0 ? t('insights.hub.emptyWatch') : watched.map(w => <div key={w} className="text-left text-deepseek-text p-2">{w}</div>)}
          </div>
        )}

        {tab === 'fusion' && (
          <div className="p-3">
            {selectedRepos.size < 2 ? (
              <div className="text-center py-8 text-deepseek-textSecondary text-[12px]">
                <Puzzle size={28} className="mx-auto mb-2 opacity-30" />
                <p>{t('insights.hub.selectRepos')}</p>
                <p className="text-[11px] mt-1">{t('insights.hub.returnForIdeas')}</p>
                <button onClick={analyzeFusion} disabled={selectedRepos.size < 2}
                  className="btn btn-primary mt-3 text-[12px] disabled:opacity-30">
                  {t('insights.hub.analyze', { count: selectedRepos.size })}
                </button>
              </div>
            ) : fusionResults ? (
              <div className="space-y-3">
                <div className="flex items-center gap-2 mb-2">
                  <span className="text-[11px] font-semibold text-deepseek-text">{t('insights.hub.ideas')}</span>
                  <span className="text-[10px] text-deepseek-textSecondary">{t('insights.hub.suggestions', { count: fusionResults.length })}</span>
                </div>
                {fusionResults.slice(0, 10).map((r, i) => (
                  <div key={i} className="p-3 rounded-xl border border-purple-500/20 bg-purple-500/5 space-y-2">
                    <div className="flex items-center justify-between">
                      <span className="text-[22px]">{r.direction.icon}</span>
                      <span className={`text-[10px] px-1.5 py-0.5 rounded-full ${r.score >= 7 ? 'bg-green-500/15 text-green-400' : r.score >= 4 ? 'bg-amber-500/15 text-amber-400' : 'bg-deepseek-hover text-deepseek-textSecondary'}`}>
                        {t('insights.hub.score', { score: r.score })}
                      </span>
                    </div>
                    <div className="text-[12px] font-medium text-deepseek-text">{t(`insights.hub.patterns.${r.direction.pattern}.name`)}</div>
                    <div className="text-[11px] text-deepseek-textSecondary leading-relaxed">{t(`insights.hub.patterns.${r.direction.pattern}.idea`, { first: r.projects[0], second: r.projects[1] })}</div>
                    <div className="flex items-center gap-1 text-[10px] text-deepseek-textSecondary">
                      {r.projects.map((p: string) => <span key={p} className="px-1.5 py-0.5 rounded bg-deepseek-hover">{p.split('/')[1]}</span>)}
                      <ArrowRight size={10} className="mx-1" />
                      <span className="text-purple-400">{t('insights.hub.integration')}</span>
                    </div>
                    <div className="flex gap-1">
                      <button className="btn btn-secondary text-[10px]">{t('insights.hub.viewPlan')}</button>
                      <button className="btn btn-secondary text-[10px]">{t('insights.hub.generateSkill')}</button>
                    </div>
                  </div>
                ))}
              </div>
            ) : (
              <div className="text-center py-8">
                <button onClick={analyzeFusion} className="btn btn-primary text-[12px]">
                  {t('insights.hub.analyze', { count: selectedRepos.size })}
                </button>
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
};

export default GitHubHubPanel;
