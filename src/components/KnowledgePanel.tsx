import React, { useState, useEffect, useCallback, useRef } from 'react';
import { Search, Plus, Trash2, FileText, GitBranch, Upload, X, Loader2, Eye, Edit3, Network, List, RefreshCw } from 'lucide-react';
import { invokeDesktop as invoke } from '../platform/native';
import { useI18n } from '../hooks/useI18n';

/* ── Types ── */
interface KnowledgeNode {
  id: string; title: string; content: string; tags: string[];
  links: string[]; backlinks: string[]; created_at: string; updated_at: string;
  source: string; file_path: string | null;
}
interface GraphEdge { source: string; target: string; weight: number; }
interface KnowledgeGraph { nodes: KnowledgeNode[]; edges: GraphEdge[]; }

/* ── API ── */
const kb = {
  list: () => invoke<KnowledgeNode[]>('kb_list'),
  get: (id: string) => invoke<KnowledgeNode | null>('kb_get', { id }),
  search: (query: string) => invoke<KnowledgeNode[]>('kb_search', { query }),
  add: (node: KnowledgeNode) => invoke<void>('kb_add', { node }),
  delete: (id: string) => invoke<void>('kb_delete', { id }),
  graph: () => invoke<KnowledgeGraph>('kb_graph'),
  import: (filePath: string, content: string) => invoke<string>('kb_import', { filePath, content }),
};

/* ── Force-Directed Graph (Canvas) ── */
interface GraphNode extends KnowledgeNode { x: number; y: number; vx: number; vy: number; }

function runForceSimulation(graphNodes: KnowledgeNode[], edges: GraphEdge[]): GraphNode[] {
  const nodes: GraphNode[] = graphNodes.map(n => ({ ...n, x: Math.random() * 500, y: Math.random() * 400, vx: 0, vy: 0 }));
  const idMap = new Map(nodes.map(n => [n.id, n]));
  const center = { x: 250, y: 200 };

  for (let iter = 0; iter < 100; iter++) {
    // Center gravity
    for (const n of nodes) { n.vx += (center.x - n.x) * 0.01; n.vy += (center.y - n.y) * 0.01; }
    // Repulsion
    for (let i = 0; i < nodes.length; i++) {
      for (let j = i + 1; j < nodes.length; j++) {
        const dx = nodes[j].x - nodes[i].x, dy = nodes[j].y - nodes[i].y;
        const dist = Math.max(Math.sqrt(dx * dx + dy * dy), 10);
        const force = 500 / (dist * dist);
        nodes[i].vx -= force * dx / dist; nodes[i].vy -= force * dy / dist;
        nodes[j].vx += force * dx / dist; nodes[j].vy += force * dy / dist;
      }
    }
    // Attraction along edges
    for (const e of edges) {
      const s = idMap.get(e.source), t = idMap.get(e.target);
      if (!s || !t) continue;
      const dx = t.x - s.x, dy = t.y - s.y;
      const dist = Math.sqrt(dx * dx + dy * dy) || 1;
      const force = (dist - 80) * 0.005;
      s.vx += force * dx / dist; s.vy += force * dy / dist;
      t.vx -= force * dx / dist; t.vy -= force * dy / dist;
    }
    // Apply velocity + damping
    for (const n of nodes) { n.x += n.vx; n.y += n.vy; n.vx *= 0.85; n.vy *= 0.85; }
  }
  return nodes;
}

export function fitGraphToCanvas<T extends { x: number; y: number }>(points: T[], width: number, height: number): T[] {
  if (!points.length) return [];
  let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
  for (const { x, y } of points) {
    minX = Math.min(minX, x); maxX = Math.max(maxX, x);
    minY = Math.min(minY, y); maxY = Math.max(maxY, y);
  }
  const scale = Math.max(0, Math.min(1, (width - 32) / (maxX - minX || 1), (height - 32) / (maxY - minY || 1)));
  return points.map(p => ({ ...p,
    x: width / 2 + (p.x - (minX + maxX) / 2) * scale,
    y: height / 2 + (p.y - (minY + maxY) / 2) * scale,
  }));
}

/* ── Component ── */
const KnowledgePanel: React.FC<{ onClose?: () => void }> = ({ onClose }) => {
  const { t } = useI18n();
  const [nodes, setNodes] = useState<KnowledgeNode[]>([]);
  const [graph, setGraph] = useState<GraphNode[]>([]);
  const [edges, setEdges] = useState<GraphEdge[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [searchQuery, setSearchQuery] = useState('');
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [viewMode, setViewMode] = useState<'graph' | 'list'>('graph');
  const [editorOpen, setEditorOpen] = useState(false);
  const [editTitle, setEditTitle] = useState('');
  const [editContent, setEditContent] = useState('');
  const [editTags, setEditTags] = useState('');
  const [titleMissing, setTitleMissing] = useState(false);
  const [hoveredId, setHoveredId] = useState<string | null>(null);
  const [importText, setImportText] = useState<string | null>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const drawnNodes = useRef<GraphNode[]>([]);

  const loadData = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const [allNodes, g] = await Promise.all([kb.list(), kb.graph()]);
      setNodes(allNodes);
      setEdges(g.edges);
      setGraph(runForceSimulation(g.nodes, g.edges));
    } catch (e) { setLoadError(String(e instanceof Error ? e.message : e)); }
    setLoading(false);
  }, []);

  useEffect(() => { loadData(); }, [loadData]);

  const drawGraph = useCallback((canvas: HTMLCanvasElement) => {
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    const dpr = window.devicePixelRatio || 1;
    canvas.width = canvas.clientWidth * dpr;
    canvas.height = canvas.clientHeight * dpr;
    ctx.scale(dpr, dpr);
    const w = canvas.clientWidth, h = canvas.clientHeight;
    const positions = fitGraphToCanvas(graph, w, h);
    drawnNodes.current = positions;

    ctx.clearRect(0, 0, w, h);

    // Draw edges
    const nodeMap = new Map(positions.map(n => [n.id, n]));
    for (const e of edges) {
      const s = nodeMap.get(e.source), t = nodeMap.get(e.target);
      if (!s || !t) continue;
      ctx.strokeStyle = (hoveredId && (e.source === hoveredId || e.target === hoveredId))
        ? 'rgba(204,124,94,0.6)' : 'rgba(150,150,150,0.2)';
      ctx.lineWidth = (hoveredId && (e.source === hoveredId || e.target === hoveredId)) ? 2 : 1;
      ctx.beginPath();
      ctx.moveTo(s.x, s.y);
      ctx.lineTo(t.x, t.y);
      ctx.stroke();
    }

    // Draw nodes
    for (const n of positions) {
      const { x, y } = n;
      const isHover = hoveredId === n.id;
      const isSelected = selectedId === n.id;
      const radius = isHover ? 14 : (isSelected ? 12 : 8);
      const color = isHover || isSelected ? "#4D6BFE" : (n.source === 'chat_auto' ? '#89b4fa' : '#a6e3a1');

      ctx.beginPath();
      ctx.arc(x, y, radius, 0, Math.PI * 2);
      ctx.fillStyle = color;
      ctx.fill();
      if (isSelected) { ctx.strokeStyle = "#4D6BFE"; ctx.lineWidth = 2; ctx.stroke(); }

      if (isHover || isSelected) {
        ctx.fillStyle = '#fff';
        ctx.font = '11px sans-serif';
        ctx.textAlign = 'center';
        ctx.fillText(n.title.length > 20 ? n.title.slice(0, 20) + '...' : n.title, x, y - 18);
      }
    }
  }, [graph, edges, hoveredId, selectedId]);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    drawGraph(canvas);
    const observer = new ResizeObserver(() => drawGraph(canvas));
    observer.observe(canvas);
    return () => observer.disconnect();
  }, [drawGraph, viewMode, loading]);

  const selectedNode = nodes.find(n => n.id === selectedId) || null;

  const handleCreate = () => {
    setSelectedId(null);
    setEditTitle('');
    setEditContent('');
    setEditTags('');
    setTitleMissing(false);
    setEditorOpen(true);
  };

  const handleSave = async () => {
    const title = editTitle.trim();
    if (!title) { setTitleMissing(true); return; }
    const now = new Date().toISOString();
    const updated: KnowledgeNode = {
      ...(selectedNode ?? { id: crypto.randomUUID(), links: [], backlinks: [], created_at: now, source: 'manual', file_path: null }),
      title, content: editContent, tags: editTags.split(',').map(t => t.trim()).filter(Boolean), updated_at: now,
    };
    await kb.add(updated);
    setSelectedId(updated.id);
    setEditorOpen(false);
    await loadData();
  };

  const handleDelete = async (id: string) => {
    await kb.delete(id);
    if (selectedId === id) { setSelectedId(null); setEditorOpen(false); }
    await loadData();
  };

  const handleImport = async () => {
    if (!importText?.trim()) return;
    const filePath = `import-${Date.now()}.md`;
    await kb.import(filePath, importText);
    setImportText(null);
    await loadData();
  };

  const filteredNodes = searchQuery ? nodes.filter(n =>
    n.title.toLowerCase().includes(searchQuery.toLowerCase()) ||
    n.content.toLowerCase().includes(searchQuery.toLowerCase()) ||
    n.tags.some(t => t.toLowerCase().includes(searchQuery.toLowerCase()))
  ) : nodes;

  return (
    <div className="h-full flex flex-col bg-deepseek-bg">
      {/* Header */}
      <div className="flex items-center justify-between px-4 py-2.5 border-b border-deepseek-border shrink-0">
        <div className="flex items-center gap-2">
          <Network size={16} className="text-accent" />
          <span className="text-[13px] font-semibold text-deepseek-text">{t('knowledge.title')}</span>
          <span className="text-[10px] text-deepseek-textSecondary bg-deepseek-hover px-1.5 py-0.5 rounded-full">{nodes.length}</span>
        </div>
        <div className="flex items-center gap-1">
          <button type="button" aria-label={t('knowledge.graphView')} title={t('knowledge.graphView')} aria-pressed={viewMode === 'graph'} onClick={() => setViewMode('graph')} className={`p-1.5 rounded ${viewMode === 'graph' ? 'bg-deepseek-hover text-accent' : 'text-deepseek-textSecondary hover:text-deepseek-text'}`}><Network size={14} /></button>
          <button type="button" aria-label={t('knowledge.listView')} title={t('knowledge.listView')} aria-pressed={viewMode === 'list'} onClick={() => setViewMode('list')} className={`p-1.5 rounded ${viewMode === 'list' ? 'bg-deepseek-hover text-accent' : 'text-deepseek-textSecondary hover:text-deepseek-text'}`}><List size={14} /></button>
          <button type="button" aria-label={t('knowledge.refresh')} title={t('knowledge.refresh')} onClick={loadData} className="p-1.5 rounded text-deepseek-textSecondary hover:text-deepseek-text"><RefreshCw size={14} /></button>
          {onClose && <button type="button" aria-label={t('knowledge.close')} title={t('knowledge.close')} onClick={onClose} className="p-1.5 rounded hover:bg-deepseek-hover text-deepseek-textSecondary"><X size={14} /></button>}
        </div>
      </div>

      {/* Search */}
      <div className="px-3 py-2 border-b border-deepseek-border">
        <div className="flex items-center gap-2 bg-deepseek-hover rounded-lg px-2.5 py-1.5">
          <Search size={13} className="text-deepseek-textSecondary" />
          <input value={searchQuery} onChange={e => setSearchQuery(e.target.value)}
            placeholder={t('knowledge.search')} className="flex-1 bg-transparent text-[12px] text-deepseek-text outline-none placeholder:text-deepseek-textSecondary/50" />
        </div>
      </div>

      {loadError && <p role="alert" className="mx-3 mt-3 text-[12px] text-danger">{t('knowledge.loadFailed', { error: loadError })}</p>}
      {/* Content */}
      <div className="flex-1 flex overflow-hidden">
        {/* Left: Graph or List */}
        <div className={`${selectedNode || editorOpen ? 'w-1/2' : 'flex-1'} border-r border-deepseek-border flex flex-col`}>
          {loading ? (
            <div className="flex-1 flex items-center justify-center"><Loader2 size={20} className="animate-spin text-accent" /></div>
          ) : viewMode === 'graph' && graph.length > 0 ? (
            <div className="flex-1 relative">
              <canvas ref={canvasRef} className="absolute inset-0 w-full h-full cursor-pointer"
                onMouseMove={e => {
                  const rect = canvasRef.current?.getBoundingClientRect();
                  if (!rect) return;
                  const mx = e.clientX - rect.left, my = e.clientY - rect.top;
                  const found = drawnNodes.current.find(n => Math.abs(n.x - mx) < 12 && Math.abs(n.y - my) < 12);
                  setHoveredId(found?.id || null);
                }}
                onClick={() => {
                  if (hoveredId) { setSelectedId(hoveredId);
                    const n = nodes.find(nn => nn.id === hoveredId);
                    if (n) { setEditTitle(n.title); setEditContent(n.content); setEditTags(n.tags.join(', ')); setEditorOpen(false); } }
                }}
              />
              <div className="absolute bottom-2 left-2 text-[10px] text-deepseek-textSecondary/50">{t('knowledge.graphHint')}</div>
            </div>
          ) : (
            <div className="flex-1 overflow-y-auto">
              {filteredNodes.length === 0 ? (
                <div className="flex flex-col items-center justify-center h-full text-deepseek-textSecondary text-[12px] gap-3">
                  <FileText size={32} className="opacity-30" />
                  <p>{searchQuery ? t('knowledge.noMatch') : t('knowledge.empty')}</p>
                </div>
              ) : filteredNodes.map(n => (
                <div key={n.id} onClick={() => { setSelectedId(n.id); setEditTitle(n.title); setEditContent(n.content); setEditTags(n.tags.join(', ')); setEditorOpen(false); }}
                  className={`flex items-start gap-2.5 px-3 py-2.5 cursor-pointer hover:bg-deepseek-hover/50 transition-colors border-b border-deepseek-border/30 ${selectedId === n.id ? 'bg-deepseek-hover/70' : ''}`}>
                  <span className="mt-0.5 text-[14px]">{n.source === 'chat_auto' ? '🧠' : '📄'}</span>
                  <div className="flex-1 min-w-0">
                    <div className="text-[12px] font-medium text-deepseek-text truncate">{n.title}</div>
                    <div className="text-[10px] text-deepseek-textSecondary truncate mt-0.5">{n.content.slice(0, 80)}</div>
                    {n.tags.length > 0 && <div className="flex gap-1 mt-1 flex-wrap">
                      {n.tags.slice(0, 3).map(t => <span key={t} className="text-[9px] px-1.5 py-0.5 rounded-full bg-accent-subtle text-accent">#{t}</span>)}
                    </div>}
                  </div>
                  <span className="text-[10px] text-deepseek-textSecondary/50 shrink-0">{n.links.length} ↦</span>
                </div>
              ))}
            </div>
          )}
          {/* Action buttons */}
          <div className="flex items-center gap-1 px-3 py-2 border-t border-deepseek-border shrink-0">
            <button type="button" onClick={handleCreate} className="flex items-center gap-1 px-2.5 py-1.5 text-[11px] bg-accent-subtle text-accent hover:brightness-95 rounded-lg transition-colors"><Plus size={12} />{t('knowledge.new')}</button>
            <button type="button" aria-expanded={importText !== null} onClick={() => setImportText(importText === null ? '' : null)} className="flex items-center gap-1 px-2.5 py-1.5 text-[11px] bg-deepseek-hover text-deepseek-textSecondary hover:text-deepseek-text rounded-lg transition-colors"><Upload size={12} />{t('knowledge.import')}</button>
          </div>
          {importText !== null && (
            <div className="px-3 py-2 border-t border-deepseek-border">
              <textarea value={importText} onChange={e => setImportText(e.target.value)}
                placeholder={t('knowledge.importPlaceholder')} className="w-full h-20 bg-deepseek-hover text-[11px] text-deepseek-text p-2 rounded-lg outline-none resize-none" />
              <button disabled={!importText.trim()} onClick={handleImport} className="mt-1 text-[11px] text-blue-400 hover:underline disabled:opacity-50">{t('knowledge.import')}</button>
            </div>
          )}
        </div>

        {/* Right: Detail */}
        {(selectedNode || editorOpen) && (
          <div className="flex-1 flex flex-col overflow-hidden">
            {editorOpen ? (
              <div className="flex-1 flex flex-col p-3 gap-2 overflow-y-auto">
                <input value={editTitle} aria-invalid={titleMissing} onChange={e => { setEditTitle(e.target.value); setTitleMissing(false); }}
                  className="w-full bg-deepseek-hover text-[14px] font-semibold text-deepseek-text px-2.5 py-1.5 rounded-lg outline-none" placeholder={t('knowledge.titleField')} />
                <textarea value={editContent} onChange={e => setEditContent(e.target.value)}
                  className="flex-1 bg-deepseek-hover text-[12px] text-deepseek-text p-2.5 rounded-lg outline-none resize-none font-mono leading-relaxed" placeholder={t('knowledge.content')} />
                <input value={editTags} onChange={e => setEditTags(e.target.value)}
                  className="w-full bg-deepseek-hover text-[11px] text-deepseek-text px-2.5 py-1.5 rounded-lg outline-none" placeholder={t('knowledge.tags')} />
                {titleMissing && <p role="alert" className="text-[12px] text-danger">{t('knowledge.titleRequired')}</p>}
                <div className="flex gap-2">
                  <button onClick={handleSave} className="px-3 py-1.5 bg-accent-subtle text-accent text-[11px] rounded-lg hover:bg-accent-subtle">{t('knowledge.save')}</button>
                  <button onClick={() => setEditorOpen(false)} className="px-3 py-1.5 bg-deepseek-hover text-deepseek-textSecondary text-[11px] rounded-lg">{t('knowledge.cancel')}</button>
                </div>
              </div>
            ) : selectedNode && (
              <div className="flex-1 overflow-y-auto p-4">
                <div className="flex items-center justify-between mb-3">
                  <h3 className="text-[14px] font-semibold text-deepseek-text">{selectedNode.title}</h3>
                  <div className="flex gap-1">
                    <button onClick={() => { setTitleMissing(false); setEditorOpen(true); }} className="p-1.5 rounded hover:bg-deepseek-hover text-deepseek-textSecondary"><Edit3 size={13} /></button>
                    <button onClick={() => handleDelete(selectedNode.id)} className="p-1.5 rounded hover:bg-red-500/10 text-red-400"><Trash2 size={13} /></button>
                  </div>
                </div>
                <div className="flex gap-1 flex-wrap mb-3">
                  {selectedNode.tags.map(t => <span key={t} className="text-[10px] px-2 py-0.5 rounded-full bg-accent-subtle text-accent">#{t}</span>)}
                  <span className="text-[9px] text-deepseek-textSecondary/50 px-1">{selectedNode.source}</span>
                </div>
                <div className="text-[12px] text-deepseek-text leading-relaxed whitespace-pre-wrap font-mono">
                  {selectedNode.content || t('knowledge.emptyNote')}
                </div>
                {selectedNode.links.length > 0 && (
                  <div className="mt-4 pt-3 border-t border-deepseek-border">
                    <span className="text-[10px] font-semibold text-deepseek-textSecondary uppercase">{t('knowledge.linksTo')}</span>
                    <div className="mt-1 flex flex-wrap gap-1">
                      {selectedNode.links.map(l => {
                        const target = nodes.find(n => n.title === l);
                        return <span key={l} className="text-[11px] px-2 py-0.5 rounded-full bg-blue-500/10 text-blue-400">{target ? l : t('knowledge.notCreated', { name: l })}</span>;
                      })}
                    </div>
                  </div>
                )}
                {selectedNode.backlinks.length > 0 && (
                  <div className="mt-3 pt-3 border-t border-deepseek-border">
                    <span className="text-[10px] font-semibold text-deepseek-textSecondary uppercase">{t('knowledge.linkedFrom')}</span>
                    <div className="mt-1 flex flex-wrap gap-1">
                      {selectedNode.backlinks.map(b => {
                        const source = nodes.find(n => n.id === b);
                        return source ? <span key={b} className="text-[11px] px-2 py-0.5 rounded-full bg-amber-500/10 text-amber-400">{source.title}</span> : null;
                      })}
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
};

export default KnowledgePanel;
