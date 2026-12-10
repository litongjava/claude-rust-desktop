import { getErrorMessage } from '../utils/errorHelpers';
import { useI18n } from '../hooks/useI18n';
import React, { useState, useEffect, useRef } from 'react';
import {
  Video, Plus, Play, Square, FolderOpen, Download, Eye, Loader2,
  RefreshCw, ExternalLink, Terminal, Check, X, Clock, Film,
  Monitor, Smartphone, FileVideo, Image, Settings, ChevronDown, Zap,
  Sparkles, Send, Wand2, Code, RotateCcw,
} from 'lucide-react';
import {
  remotionService,
  generateRemotionCode,
  writeGeneratedCode,
  type RemotionProject,
  type CompositionInfo,
  type RenderRequest,
  type RenderResponse,
  REMOTION_TEMPLATES,
  RENDER_PRESETS,
  OUTPUT_FORMATS,
} from '../services/remotionService';

// ━━━━━━━━━━━━━━━━━ Types ━━━━━━━━━━━━━━━━━

interface RemotionMotionPanelProps {
  onRenderComplete?: (outputPath: string) => void;
  onOpenInStudio?: (projectPath: string) => void;
  initialPrompt?: string;
}

type PanelView = 'ai-generate' | 'projects' | 'create' | 'compositions' | 'render';
type PanelError = string | { key: string; params?: Record<string, string | number> };
const exampleIds = ['logo', 'product', 'transition', 'chart', 'typing'];

// ━━━━━━━━━━━━━━━━━ COMPONENT ━━━━━━━━━━━━━━━━━

const RemotionMotionPanel: React.FC<RemotionMotionPanelProps> = ({ onRenderComplete, onOpenInStudio, initialPrompt }) => {
  const { t } = useI18n();
  // Project state
  const [projects, setProjects] = useState<RemotionProject[]>([]);
  const [activeProject, setActiveProject] = useState<RemotionProject | null>(null);
  const [compositions, setCompositions] = useState<CompositionInfo[]>([]);

  // View state
  const [view, setView] = useState<PanelView>('ai-generate');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<PanelError | null>(null);

  // AI generation state
  const [aiPrompt, setAiPrompt] = useState('');
  const [aiGenerating, setAiGenerating] = useState(false);
  const [aiStreamingText, setAiStreamingText] = useState('');
  const [aiGeneratedCode, setAiGeneratedCode] = useState('');
  const [aiSelectedModel, setAiSelectedModel] = useState('claude-sonnet-4-6');
  const [aiOutputDir, setAiOutputDir] = useState('C:\\Users\\user\\remotion-projects');

  // Create state
  const [newProjectName, setNewProjectName] = useState('');
  const [newProjectDir, setNewProjectDir] = useState('');
  const [selectedTemplate, setSelectedTemplate] = useState('hello-world');
  const [creating, setCreating] = useState(false);

  // Render state
  const [selectedComposition, setSelectedComposition] = useState<string>('');
  const [outputPath, setOutputPath] = useState('');
  const [fps, setFps] = useState(30);
  const [useCustomFps, setUseCustomFps] = useState(false);
  const [rendering, setRendering] = useState(false);
  const [renderResult, setRenderResult] = useState<RenderResponse | null>(null);

  // Studio state
  const [studioPort] = useState(3000);
  const [studioRunning, setStudioRunning] = useState(false);

  // Preset state
  const [selectedPreset, setSelectedPreset] = useState(1); // YouTube 1080p
  const [outputFormat, setOutputFormat] = useState('mp4');

  // ── Load projects on mount ──
  useEffect(() => { loadProjects(); }, []);

  // ── Pre-fill prompt from DesignPage ──
  useEffect(() => {
    if (initialPrompt && initialPrompt.trim()) {
      setAiPrompt(initialPrompt.trim());
      setView('ai-generate');
    }
  }, [initialPrompt]);

  const loadProjects = async () => {
    setLoading(true);
    try {
      const homeDir = aiOutputDir || 'C:\\Users\\user';
      const found = await remotionService.scanProjects(homeDir);
      setProjects(found);
    } catch {
      setProjects([]);
    } finally {
      setLoading(false);
    }
  };

  const getHomeDir = async (): Promise<string> => {
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      const path = await invoke('get_app_path') as string;
      return path.split('\\').slice(0, -1).join('\\') || 'C:\\Users\\user';
    } catch {
      return 'C:\\Users\\user';
    }
  };

  // ━━━━━━━━━━━━━━ AI GENERATION ━━━━━━━━━━━━━━

  const handleAIGenerate = async () => {
    if (!aiPrompt.trim()) return;
    setAiGenerating(true);
    setAiStreamingText('');
    setAiGeneratedCode('');
    setError(null);

    const result = await generateRemotionCode(
      aiPrompt.trim(),
      aiSelectedModel,
      (streaming) => setAiStreamingText(streaming),
    );

    setAiGenerating(false);

    if (!result.success) {
      setError(result.error || { key: 'motion.errors.generate' });
      return;
    }

    setAiGeneratedCode(result.code || '');
    // Auto-proceed to create project
    if (result.code) {
      await handleCreateFromAI(result.code);
    }
  };

  const handleCreateFromAI = async (code: string) => {
    setError(null);
    setLoading(true);

    // Generate project name from the prompt
    const projectName = 'ai-video-' + Date.now().toString(36);
    const targetDir = aiOutputDir;

    try {
      // 1. Create the Remotion project
      const project = await remotionService.createProject(projectName, targetDir, 'blank');
      setActiveProject(project);

      // 2. Wait for npm install (create-video does this automatically)
      // 3. Write AI-generated code
      const written = await writeGeneratedCode(project.path, code);
      if (!written) {
        setError({ key: 'motion.errors.write' });
        setLoading(false);
        return;
      }

      // 4. Refresh project state
      project.has_node_modules = true;
      setProjects(prev => [project, ...prev]);

      // 5. Try to list compositions
      try {
        const comps = await remotionService.listCompositions(project.path);
        setCompositions(comps);
        if (comps.length > 0) {
          setSelectedComposition(comps[0].id);
          setFps(comps[0].fps);
        }
      } catch {
        // Code may need manual tweaking — proceed anyway
        setError({ key: 'motion.errors.generatedProject' });
      }

      setView('compositions');
      setLoading(false);
      setAiPrompt('');
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'motion.errors.create' });
      setLoading(false);
    }
  };

  // ━━━━━━━━━━━━━━ MANUAL CREATE ━━━━━━━━━━━━━━

  const handleCreateProject = async () => {
    if (!newProjectName.trim() || !newProjectDir.trim()) return;
    setCreating(true);
    setError(null);
    try {
      const project = await remotionService.createProject(
        newProjectName.trim(), newProjectDir.trim(), selectedTemplate,
      );
      setProjects(prev => [project, ...prev]);
      setActiveProject(project);
      setView('projects');
      setNewProjectName('');
      setNewProjectDir('');
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'motion.errors.create' });
    } finally { setCreating(false); }
  };

  // ━━━━━━━━━━━━━━ COMPOSITIONS ━━━━━━━━━━━━━━

  const handleLoadCompositions = async (project: RemotionProject) => {
    setLoading(true);
    setError(null);
    try {
      const comps = await remotionService.listCompositions(project.path);
      setCompositions(comps);
      setActiveProject(project);
      if (comps.length > 0) {
        setSelectedComposition(comps[0].id);
        setFps(comps[0].fps);
      }
      setView('compositions');
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'motion.errors.compositions' });
    } finally { setLoading(false); }
  };

  // ━━━━━━━━━━━━━━ STUDIO ━━━━━━━━━━━━━━

  const handleStartStudio = async (project: RemotionProject) => {
    setLoading(true);
    setError(null);
    try {
      await remotionService.startStudio(project.path, studioPort);
      setStudioRunning(true);
      onOpenInStudio?.(project.path);
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'motion.errors.studio', params: { port: studioPort } });
    } finally { setLoading(false); }
  };

  // ━━━━━━━━━━━━━━ RENDER ━━━━━━━━━━━━━━

  const defaultOutputPath = activeProject
    ? `${activeProject.path}\\out\\${selectedComposition}${OUTPUT_FORMATS.find(f => f.id === outputFormat)?.ext || '.mp4'}`
    : '';

  const handleRender = async () => {
    if (!activeProject || !selectedComposition) return;
    setRendering(true);
    setRenderResult(null);
    setError(null);

    const outputFile = outputPath || defaultOutputPath;

    const preset = RENDER_PRESETS[selectedPreset];
    const request: RenderRequest = {
      projectPath: activeProject.path,
      compositionId: selectedComposition,
      outputPath: outputFile,
      fps: useCustomFps ? fps : (preset.fps > 0 ? preset.fps : undefined),
    };

    try {
      const result = await remotionService.render(request);
      setRenderResult(result);
      if (result.success) {
        onRenderComplete?.(result.output_file);
      }
    } catch (e: unknown) {
      setError(getErrorMessage(e, '') || { key: 'motion.errors.render' });
    } finally { setRendering(false); }
  };

  // ━━━━━━━━━━━━━━ STYLES ━━━━━━━━━━━━━━

  const btnPrimary = 'btn btn-primary h-auto px-3 py-1.5 text-[12px]';
  const btnSecondary = 'btn btn-secondary h-auto px-3 py-1.5 text-[12px]';
  const inputClass = 'field-control text-[13px]';
  const labelClass = "block text-[12px] text-deepseek-textSecondary mb-1.5";

  // ━━━━━━━━━━━━━━ RENDER ━━━━━━━━━━━━━━

  return (
    <div className="flex-1 h-full bg-deepseek-bg flex flex-col overflow-hidden">
      {/* ── Header ── */}
      <div className="flex items-center justify-between px-4 py-3 border-b border-deepseek-border flex-shrink-0">
        <div className="flex items-center gap-2">
          <div className="w-7 h-7 rounded-lg flex items-center justify-center bg-deepseek-hover">
            <Video size={15} className="text-deepseek-text" />
          </div>
          <h2 className="text-[14px] font-semibold text-deepseek-text">{t('motion.title')}</h2>
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={() => { setView('ai-generate'); setError(null); setAiGeneratedCode(''); }}
            className={view === 'ai-generate' ? btnPrimary : btnSecondary}
          >
            <Sparkles size={13} />
            {t('motion.generateTab')}
          </button>
          <button
            onClick={() => { setView('projects'); setError(null); }}
            className={view === 'projects' ? btnPrimary : btnSecondary}
          >
            <FolderOpen size={13} />
            {t('sidebar.projects')}
          </button>
          <button
            onClick={() => { setView('create'); setError(null); }}
            className={btnSecondary}
          >
            <Plus size={13} />
            {t('motion.createTab')}
          </button>
        </div>
      </div>

      {/* ── Error banner ── */}
      {error && (
        <div className="mx-4 mt-3 px-3 py-2 bg-red-500/10 border border-red-500/20 rounded-lg text-[12px] text-red-400 flex items-start justify-between">
          <span className="flex-1" role="alert">{typeof error === 'string' ? error : t(error.key, error.params)}</span>
          <button onClick={() => setError(null)} className="btn btn-secondary h-auto p-0.5" aria-label={t('sidebar.dismissError')}>
            <X size={14} />
          </button>
        </div>
      )}

      {/* ── Content ── */}
      <div className="flex-1 overflow-y-auto p-4">

        {/* ════════════════ AI GENERATE VIEW ════════════════ */}
        {view === 'ai-generate' && (
          <div className="space-y-4">
            <div className="text-center py-4">
              <div className="w-16 h-16 rounded-2xl bg-deepseek-hover flex items-center justify-center mx-auto mb-3">
                <Wand2 size={28} className="text-deepseek-text" />
              </div>
              <h3 className="text-[15px] font-semibold text-deepseek-text">{t('motion.generateTitle')}</h3>
              <p className="text-[12px] text-deepseek-textSecondary mt-1">
                {t('motion.generateHint')}
              </p>
            </div>

            {/* Model selector */}
            <div className="flex items-center gap-2">
              <label htmlFor="motion-model" className="text-[11px] text-deepseek-textSecondary">{t('chatChrome.model')}</label>
              <select id="motion-model"
                value={aiSelectedModel}
                onChange={e => setAiSelectedModel(e.target.value)}
                className="field-control h-auto w-auto px-2 py-0.5 text-[12px]"
              >
                <option value="claude-sonnet-4-6">Claude Sonnet 4.6</option>
                <option value="claude-opus-4-7">Claude Opus 4.7</option>
                <option value="claude-3-5-sonnet-latest">Claude 3.5 Sonnet</option>
              </select>
              <div className="flex-1" />
              <label htmlFor="motion-output-folder" className="text-[11px] text-deepseek-textSecondary">{t('motion.outputFolder')}</label>
              <input id="motion-output-folder"
                value={aiOutputDir}
                onChange={e => setAiOutputDir(e.target.value)}
                className="field-control h-auto w-48 px-2 py-0.5 text-[12px]"
                placeholder={t('motion.exampleValue', { value: 'C:\\Users\\user\\remotion-projects' })}
              />
            </div>

            {/* Prompt input */}
            <div>
              <label htmlFor="motion-prompt" className={labelClass}>{t('motion.prompt')}</label>
              <div className="relative">
                <textarea id="motion-prompt"
                  value={aiPrompt}
                  onChange={e => setAiPrompt(e.target.value)}
                  placeholder={t('motion.promptExample')}
                  className={`${inputClass} h-auto resize-none`}
                  rows={4}
                  disabled={aiGenerating}
                  onKeyDown={e => {
                    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
                      handleAIGenerate();
                    }
                  }}
                />
                <div className="absolute bottom-2 right-2 text-[11px] text-deepseek-textSecondary">
                  {!aiGenerating && t('designPage.sendHint')}
                </div>
              </div>
            </div>

            {/* Quick examples */}
            <div className="flex flex-wrap gap-1.5">
              {exampleIds.map(id => (
                <button
                  key={id}
                  onClick={() => setAiPrompt(t(`motion.examples.${id}`))}
                  className="btn btn-secondary h-auto whitespace-normal px-2 py-1 text-[11px]"
                  disabled={aiGenerating}
                >
                  {t(`motion.examples.${id}`)}
                </button>
              ))}
            </div>

            {/* Generate button */}
            <div className="flex gap-2">
              <button
                onClick={handleAIGenerate}
                disabled={aiGenerating || !aiPrompt.trim()}
                className={`${btnPrimary} px-4 py-2 text-[13px]`}
              >
                {aiGenerating ? (
                  <><Loader2 size={14} className="animate-spin" /> {t('motion.generatingCode')}</>
                ) : (
                  <><Sparkles size={14} /> {t('motion.generate')}</>
                )}
              </button>
              {aiGenerating && (
                <button onClick={() => { setAiGenerating(false); }} className={btnSecondary}>
                  <Square size={12} /> {t('chat.stop')}
                </button>
              )}
            </div>

            {/* AI streaming preview */}
            {aiStreamingText && (
              <div className="p-3 bg-deepseek-input border border-deepseek-border rounded-lg max-h-64 overflow-y-auto">
                <div className="flex items-center gap-2 mb-2">
                  <span className="w-2 h-2 rounded-full bg-green-400 animate-pulse" />
                  <span className="text-[11px] text-deepseek-textSecondary">
                    {aiGenerating ? t('designPage.generating') : t('motion.generated')}
                  </span>
                </div>
                <pre className="text-[11px] text-deepseek-text font-mono whitespace-pre-wrap">
                  {aiStreamingText.slice(-3000)}
                </pre>
              </div>
            )}

            {/* Generated code preview */}
            {aiGeneratedCode && !aiGenerating && (
              <div className="p-3 bg-green-500/5 border border-green-500/20 rounded-lg">
                <div className="flex items-center justify-between mb-2">
                  <span className="text-[13px] font-medium text-green-400 flex items-center gap-1.5">
                    <Check size={14} />
                    {t('motion.generatedLines', { count: aiGeneratedCode.split('\n').length })}
                  </span>
                  <button
                    onClick={() => handleCreateFromAI(aiGeneratedCode)}
                    className={btnPrimary}
                    disabled={loading}
                  >
                    {loading ? <Loader2 size={12} className="animate-spin" /> : <Play size={12} />}
                    {t('sidebar.createProject')}
                  </button>
                </div>
                <pre className="text-[11px] text-deepseek-textSecondary font-mono max-h-32 overflow-y-auto whitespace-pre-wrap">
                  {aiGeneratedCode.slice(0, 1500)}
                </pre>
              </div>
            )}
          </div>
        )}

        {/* ════════════════ PROJECTS VIEW ════════════════ */}
        {view === 'projects' && (
          <div className="space-y-4">
            <div className="flex items-center justify-between">
              <h3 className="text-[15px] font-semibold text-deepseek-text">
                {t('motion.projectCount', { count: projects.length })}
              </h3>
              <button onClick={loadProjects} disabled={loading} className={btnSecondary}>
                <RefreshCw size={13} className={loading ? 'animate-spin' : ''} />
                {t('customize.refresh')}
              </button>
            </div>

            {loading && projects.length === 0 && (
              <div className="flex items-center justify-center py-12 text-deepseek-textSecondary">
                <Loader2 size={20} className="animate-spin mr-2" />
                <span className="text-[13px]">{t('motion.scanning')}</span>
              </div>
            )}

            {!loading && projects.length === 0 && (
              <div className="flex flex-col items-center justify-center py-12 text-deepseek-textSecondary">
                <div className="w-14 h-14 rounded-2xl bg-deepseek-hover flex items-center justify-center mb-3">
                  <Video size={24} className="opacity-40" />
                </div>
                <p className="text-[14px] font-medium text-deepseek-text mb-1">{t('motion.emptyProjects')}</p>
                <p className="text-[12px] mb-4">
                  {t('motion.emptyProjectsHint')}
                </p>
                <div className="flex gap-2">
                  <button onClick={() => setView('ai-generate')} className={btnPrimary}>
                    <Sparkles size={13} />
                    {t('motion.generateTab')}
                  </button>
                  <button onClick={() => setView('create')} className={btnPrimary}>
                    <Plus size={13} />
                    {t('motion.createTab')}
                  </button>
                </div>
              </div>
            )}

            <div className="space-y-2">
              {projects.map(project => (
                <div key={project.path} className="p-3 bg-deepseek-input border border-deepseek-border rounded-lg hover:bg-deepseek-hover/50 transition-colors">
                  <div className="flex items-center justify-between">
                    <div className="flex-1 min-w-0">
                      <p className="text-[13px] font-medium text-deepseek-text truncate">{project.name}</p>
                      <p className="text-[11px] text-deepseek-textSecondary truncate mt-0.5">{project.path}</p>
                      <div className="flex items-center gap-2 mt-1.5">
                        <span className={`px-1.5 py-0.5 rounded text-[10px] font-medium ${
                          project.has_node_modules ? 'bg-green-500/10 text-green-400' : 'bg-yellow-500/10 text-yellow-400'
                        }`}>
                          {project.has_node_modules ? t('livePreview.ready') : t('motion.needsDependencies')}
                        </span>
                      </div>
                    </div>
                    <div className="flex items-center gap-1 flex-shrink-0 ml-3">
                      {!project.has_node_modules && (
                        <button onClick={async () => {
                          try { await remotionService.installDeps(project.path); project.has_node_modules = true; setProjects([...projects]); }
                          catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'motion.errors.dependencies' }); }
                        }} className={btnSecondary} title={t('motion.installDependencies')}>
                          <Download size={12} />
                        </button>
                      )}
                      <button onClick={() => handleLoadCompositions(project)} className={btnSecondary} title={t('motion.viewCompositions')}>
                        <Film size={12} />
                      </button>
                      <button onClick={() => handleStartStudio(project)} className={btnSecondary} title={t('designPage.openRemotion')}>
                        <Monitor size={12} />
                      </button>
                      <button onClick={() => remotionService.openInEditor(project.path)} className={btnSecondary} title={t('motion.openEditor')}>
                        <ExternalLink size={12} />
                      </button>
                    </div>
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}

        {/* ════════════════ CREATE VIEW ════════════════ */}
        {view === 'create' && (
          <div className="space-y-4">
            <h3 className="text-[15px] font-semibold text-deepseek-text">{t('motion.createTitle')}</h3>

            <div>
              <label htmlFor="motion-project-name" className={labelClass}>{t('projectDialogs.name')}</label>
              <input id="motion-project-name" value={newProjectName} onChange={e => setNewProjectName(e.target.value)}
                placeholder={t('motion.exampleValue', { value: 'my-remotion-video' })} className={inputClass} />
            </div>

            <div>
              <label htmlFor="motion-target-folder" className={labelClass}>{t('motion.targetFolder')}</label>
              <input id="motion-target-folder" value={newProjectDir} onChange={e => setNewProjectDir(e.target.value)}
                placeholder={t('motion.exampleValue', { value: 'C:\\Users\\user\\projects' })} className={inputClass} />
            </div>

            <div>
              <label className={labelClass}>{t('services.project.template')}</label>
              <div className="grid grid-cols-2 gap-2">
                {REMOTION_TEMPLATES.map(tpl => (
                  <button key={tpl.id} onClick={() => setSelectedTemplate(tpl.id)}
                    className={`btn btn-secondary block h-auto whitespace-normal p-3 text-left ${
                      selectedTemplate === tpl.id
                        ? 'border-accent bg-deepseek-hover'
                        : 'border-deepseek-border hover:border-deepseek-textSecondary/30'
                    }`}>
                    <p className="text-[13px] font-medium text-deepseek-text">{t(`motion.templates.${tpl.id}.name`)}</p>
                    <p className="text-[11px] text-deepseek-textSecondary mt-0.5">{t(`motion.templates.${tpl.id}.description`)}</p>
                  </button>
                ))}
              </div>
            </div>

            <div className="flex gap-2 pt-2">
              <button onClick={handleCreateProject}
                disabled={creating || !newProjectName.trim() || !newProjectDir.trim()}
                className={btnPrimary}>
                {creating ? <Loader2 size={13} className="animate-spin" /> : <Plus size={13} />}
                {creating ? t('projectDialogs.creating') : t('sidebar.createProject')}
              </button>
              <button onClick={() => setView('projects')} className={btnSecondary}>{t('common.cancel')}</button>
            </div>
          </div>
        )}

        {/* ════════════════ COMPOSITIONS VIEW ════════════════ */}
        {view === 'compositions' && activeProject && (
          <div className="space-y-4">
            <div className="flex items-center justify-between">
              <div>
                <h3 className="text-[15px] font-semibold text-deepseek-text">{activeProject.name}</h3>
                <p className="text-[11px] text-deepseek-textSecondary mt-0.5">{activeProject.path}</p>
              </div>
              <div className="flex items-center gap-1">
                <button onClick={() => handleStartStudio(activeProject)} className={btnSecondary}>
                  <Play size={12} /> {t('designPage.openRemotion')}
                </button>
                <button onClick={() => handleLoadCompositions(activeProject)} className={btnSecondary} aria-label={t('customize.refresh')}>
                  <RefreshCw size={12} className={loading ? 'animate-spin' : ''} />
                </button>
              </div>
            </div>

            {compositions.length === 0 ? (
              <div className="p-4 bg-yellow-500/5 border border-yellow-500/20 rounded-lg text-center">
                <p className="text-[13px] text-yellow-400">{t('motion.emptyCompositions')}</p>
                <p className="text-[11px] text-deepseek-textSecondary mt-1">
                  {t('motion.emptyCompositionsHint', { component: '<Composition>', file: 'src/Root.tsx' })}
                </p>
              </div>
            ) : (
              <>
                <div className="space-y-2">
                  {compositions.map(comp => (
                    <button key={comp.id} onClick={() => { setSelectedComposition(comp.id); setFps(comp.fps); }}
                      className={`btn btn-secondary block h-auto w-full whitespace-normal p-3 text-left ${
                        selectedComposition === comp.id
                          ? 'border-accent bg-deepseek-hover'
                          : 'border-deepseek-border hover:border-deepseek-textSecondary/30'
                      }`}>
                      <div className="flex items-center justify-between">
                        <p className="text-[13px] font-medium text-deepseek-text">{comp.id}</p>
                        <span className="text-[10px] text-deepseek-textSecondary bg-deepseek-hover px-1.5 py-0.5 rounded">
                          {t('motion.dimensions', { width: comp.width, height: comp.height })}
                        </span>
                      </div>
                      <div className="flex items-center gap-3 mt-1 text-[11px] text-deepseek-textSecondary">
                        <span>{t('motion.frameCount', { count: comp.duration_in_frames })}</span>
                        <span>{t('motion.frameRate', { fps: comp.fps })}</span>
                        <span>{t('motion.seconds', { seconds: (comp.duration_in_frames / comp.fps).toFixed(1) })}</span>
                      </div>
                    </button>
                  ))}
                </div>

                {/* ── Render controls ── */}
                <div className="p-4 bg-deepseek-input border border-deepseek-border rounded-lg space-y-3">
                  <h4 className="text-[13px] font-semibold text-deepseek-text flex items-center gap-2">
                    <Settings size={13} /> {t('motion.renderSettings')}
                  </h4>

                  <div>
                    <label className={labelClass}>{t('motion.outputPreset')}</label>
                    <div className="flex flex-wrap gap-1.5">
                      {RENDER_PRESETS.map((preset, i) => (
                        <button key={preset.label} onClick={() => setSelectedPreset(i)}
                          className={`${selectedPreset === i ? btnPrimary : btnSecondary} px-2.5 py-1 text-[11px]`}>
                          {preset.label === 'Custom' ? t('motion.customPreset') : preset.label}
                        </button>
                      ))}
                    </div>
                  </div>

                  <div className="flex items-center gap-3">
                    <label className="flex items-center gap-1.5 text-[12px] text-deepseek-textSecondary">
                      <input type="checkbox" checked={useCustomFps}
                        onChange={e => setUseCustomFps(e.target.checked)} className="rounded" />
                      {t('motion.customFps')}
                    </label>
                    {useCustomFps && (
                      <input type="number" value={fps} onChange={e => setFps(Number(e.target.value))}
                        aria-label={t('motion.customFps')} className="field-control h-auto w-20 px-2 py-1 text-[12px]"
                        min={1} max={120} />
                    )}
                  </div>

                  <div>
                    <label className={labelClass}>{t('motion.outputFormat')}</label>
                    <div className="flex gap-1.5">
                      {OUTPUT_FORMATS.map(fmt => (
                        <button key={fmt.id} onClick={() => setOutputFormat(fmt.id)}
                          className={`${outputFormat === fmt.id ? btnPrimary : btnSecondary} py-1 text-[11px]`}>{fmt.label}</button>
                      ))}
                    </div>
                  </div>

                  <div>
                    <label htmlFor="motion-output-path" className={labelClass}>{t('motion.outputPath')}</label>
                    <input id="motion-output-path" value={outputPath} onChange={e => setOutputPath(e.target.value)}
                      placeholder={t('motion.defaultPath', { path: defaultOutputPath })}
                      className={inputClass} />
                  </div>

                  <div className="flex gap-2 pt-1">
                    <button onClick={handleRender} disabled={rendering || !selectedComposition} className={btnPrimary}>
                      {rendering ? <Loader2 size={13} className="animate-spin" /> : <Zap size={13} />}
                      {rendering ? t('motion.rendering') : t('motion.render')}
                    </button>
                    <button onClick={async () => {
                      if (!activeProject || !selectedComposition) return;
                      try {
                        const stillPath = `${activeProject.path}\\out\\${selectedComposition}_frame.png`;
                        await remotionService.still(activeProject.path, selectedComposition, stillPath, 0);
                      } catch (e: unknown) { setError(getErrorMessage(e, '') || { key: 'motion.errors.frame' }); }
                    }} className={btnSecondary}>
                      <Image size={13} /> {t('motion.saveFrame')}
                    </button>
                  </div>

                  {renderResult && (
                    <div className={`p-3 rounded-lg border ${
                      renderResult.success
                        ? 'bg-green-500/5 border-green-500/20'
                        : 'bg-red-500/5 border-red-500/20'
                    }`}>
                      <div className="flex items-center gap-2">
                        {renderResult.success ? <Check size={14} className="text-green-400" /> : <X size={14} className="text-red-400" />}
                        <span className={`text-[13px] font-medium ${renderResult.success ? 'text-green-400' : 'text-red-400'}`}>
                          {renderResult.success ? t('motion.renderComplete') : t('motion.errors.render')}
                        </span>
                      </div>
                      {renderResult.success && (
                        <div className="mt-2 text-[12px] text-deepseek-textSecondary space-y-0.5">
                          <p>{t('motion.outputFile', { path: renderResult.output_file })}</p>
                          <p>{t('motion.renderTime', { seconds: renderResult.duration_secs.toFixed(1) })}</p>
                        </div>
                      )}
                      {renderResult.error && (
                        <p className="mt-1.5 text-[11px] text-red-400 font-mono whitespace-pre-wrap max-h-24 overflow-y-auto">
                          {renderResult.error}
                        </p>
                      )}
                    </div>
                  )}
                </div>
              </>
            )}
          </div>
        )}

      </div>

      {/* ── Footer ── */}
      <div className="px-4 py-2 border-t border-deepseek-border bg-deepseek-surface flex items-center justify-between flex-shrink-0">
        <span className="text-[11px] text-deepseek-textSecondary">
          {studioRunning ? t('motion.studioPort', { port: studioPort }) : t('livePreview.ready')}
        </span>
        <span className="text-[11px] text-deepseek-textSecondary">
          {t('motion.projectCount', { count: projects.length })}
        </span>
      </div>
    </div>
  );
};

export default RemotionMotionPanel;
