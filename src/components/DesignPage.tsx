import React, { useState, useEffect, useRef } from 'react';
import { useNavigate } from 'react-router-dom';
import { ArrowLeft, Plus, Trash2, Play, Sparkles, Monitor, Smartphone, FileText, Video, Palette, Zap, Eye, Download, ExternalLink, Loader2, Send, X, Grid3X3 } from 'lucide-react';
import { previewService, skillService, type SkillInfo } from '../services/previewService';
import { SkillGallery, DesignPanel, DesignCanvas } from './design';
import type { DesignCanvasRef, SavedDesign } from './design';
import RemotionMotionPanel from './RemotionMotionPanel';
import LivePreviewPanel from './LivePreviewPanel';
import { useI18n } from '../hooks/useI18n';

interface DesignProject {
  id: string;
  title: string;
  type: 'prototype' | 'slides' | 'motion' | 'infographic' | 'review';
  prompt: string;
  createdAt: number;
  status: 'draft' | 'generating' | 'completed' | 'failed';
  htmlContent?: string;
  previewUrl?: string;
  skillId?: string;
}

const DESIGN_TYPES = [
  { id: 'prototype', icon: Smartphone, color: '#8B5CF6' },
  { id: 'slides', icon: FileText, color: '#3B82F6' },
  { id: 'motion', icon: Video, color: '#EC4899' },
  { id: 'infographic', icon: Palette, color: '#10B981' },
  { id: 'review', icon: Eye, color: '#F59E0B' },
];

const DESIGN_STYLES = [
  { id: 'pentagram', color: '#1a1a2e' },
  { id: 'field', color: '#0f3460' },
  { id: 'kenya-hara', color: '#e8e8e8' },
  { id: 'sagmeister', color: '#e94560' },
  { id: 'apple', color: '#16213e' },
];

const DesignPage = () => {
  const { t, locale } = useI18n();
  const typeLabel = (id?: string) => id ? t(`designPage.type_${id}`) : '';
  const navigate = useNavigate();
  const [projects, setProjects] = useState<DesignProject[]>([]);
  const [showNewProject, setShowNewProject] = useState(false);
  const [selectedType, setSelectedType] = useState<string>('');
  const [inputPrompt, setInputPrompt] = useState('');
  const [selectedStyle, setSelectedStyle] = useState<string>('');
  const [generating, setGenerating] = useState(false);
  const [previewProject, setPreviewProject] = useState<DesignProject | null>(null);
  const [designSkills, setDesignSkills] = useState<SkillInfo[]>([]);
  const [selectedSkill, setSelectedSkill] = useState<string>('');
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const canvasRef = useRef<DesignCanvasRef>(null);
  const [previewContent, setPreviewContent] = useState<string>('');
  const [isPreviewLoading, setIsPreviewLoading] = useState(false);
  const [activeTab, setActiveTab] = useState<'projects' | 'gallery' | 'live'>('projects');
  const [savedDesigns, setSavedDesigns] = useState<SavedDesign[]>([]);
  const [liveMode, setLiveMode] = useState(false);
  const [remotionMode, setRemotionMode] = useState(false);
  const [remotionProjectPath, setRemotionProjectPath] = useState<string>('');
  const [lastMotionPrompt, setLastMotionPrompt] = useState('');

  useEffect(() => {
    loadProjects();
    loadDesignSkills();
    loadSavedDesigns();
  }, []);

  useEffect(() => {
    if (previewProject?.htmlContent) {
      loadPreviewContent(previewProject.id);
    }
  }, [previewProject]);

  const loadProjects = () => {
    try {
      const saved = localStorage.getItem('design_projects');
      setProjects(saved ? JSON.parse(saved) : []);
    } catch {
      setProjects([]);
    }
  };

  const loadDesignSkills = async () => {
    try {
      const skills = await skillService.listDesignSkills();
      setDesignSkills(skills);
    } catch (error) {
      console.error('Failed to load design skills:', error);
    }
  };

  const loadSavedDesigns = () => {
    try {
      const saved = localStorage.getItem('design_saved_designs');
      setSavedDesigns(saved ? JSON.parse(saved) : []);
    } catch {
      setSavedDesigns([]);
    }
  };

  const handleSaveDesign = (name: string, content: string) => {
    const newDesign: SavedDesign = {
      id: Date.now().toString(),
      name,
      content,
      createdAt: Date.now(),
    };
    const updated = [newDesign, ...savedDesigns];
    localStorage.setItem('design_saved_designs', JSON.stringify(updated));
    setSavedDesigns(updated);
  };

  const handleLoadDesign = (design: SavedDesign) => {
    if (canvasRef.current) {
      canvasRef.current.sendMessage({ type: 'set_content', payload: { html: extractHtml(design.content) } });
      setLiveMode(true);
      setActiveTab('live');
    }
  };

  const handleDeleteDesign = (id: string) => {
    const updated = savedDesigns.filter(d => d.id !== id);
    localStorage.setItem('design_saved_designs', JSON.stringify(updated));
    setSavedDesigns(updated);
  };

  const handleApplyDesign = (content: string) => {
    if (previewProject) {
      previewService.setPreview(previewProject.id, content, 'text/html');
    }
  };

  const saveProjects = (newProjects: DesignProject[]) => {
    localStorage.setItem('design_projects', JSON.stringify(newProjects));
    setProjects(newProjects);
  };

  const loadPreviewContent = async (projectId: string) => {
    setIsPreviewLoading(true);
    try {
      const preview = await previewService.getPreview(projectId);
      if (preview) {
        setPreviewContent(preview.content);
      } else if (previewProject?.htmlContent?.startsWith('/')) {
        const response = await fetch(previewProject.htmlContent);
        setPreviewContent(await response.text());
      }
    } catch (error) {
      console.error('Failed to load preview content:', error);
    } finally {
      setIsPreviewLoading(false);
    }
  };

  const handleGenerate = async () => {
    if (!inputPrompt.trim() || !selectedType) return;

    const project: DesignProject = {
      id: Date.now().toString(),
      title: inputPrompt.slice(0, 30) + (inputPrompt.length > 30 ? '...' : ''),
      type: selectedType as DesignProject['type'],
      prompt: inputPrompt,
      createdAt: Date.now(),
      status: 'generating',
      skillId: selectedSkill || undefined,
    };

    const updated = [project, ...projects];
    saveProjects(updated);

    // Motion type uses Remotion engine
    if (selectedType === 'motion') {
      const completedProject: DesignProject = { ...project, status: 'completed', htmlContent: '' };
      const finalProjects = updated.map(p => p.id === project.id ? completedProject : p);
      saveProjects(finalProjects);
      setLastMotionPrompt(inputPrompt);
      setShowNewProject(false);
      setInputPrompt('');
      setSelectedType('');
      setSelectedStyle('');
      setSelectedSkill('');
      setGenerating(false);
      setRemotionMode(true);
      return;
    }

    // All other types: open LivePreviewPanel with real AI generation
    const readyProject: DesignProject = { ...project, status: 'completed' };
    const finalProjects = updated.map(p => p.id === project.id ? readyProject : p);
    saveProjects(finalProjects);
    setShowNewProject(false);
    setInputPrompt('');
    setSelectedType('');
    setSelectedStyle('');
    setSelectedSkill('');
    setGenerating(false);
    setPreviewProject(readyProject);
  };

  const handleDeleteProject = (id: string) => {
    if (!confirm(t('designPage.confirmDelete'))) return;
    const updated = projects.filter(p => p.id !== id);
    saveProjects(updated);
    if (previewProject?.id === id) setPreviewProject(null);
  };

  const handlePreview = (project: DesignProject) => {
    setPreviewProject(project);
  };

  const handleGallerySkillSelect = (skill: SkillInfo) => {
    const od = skill.od_metadata;
    if (od?.mode) {
      const modeMap: Record<string, string> = {
        prototype: 'prototype',
        deck: 'slides',
        image: 'infographic',
        video: 'motion',
        review: 'review',
      };
      const mappedType = modeMap[od.mode] || 'prototype';
      setSelectedType(mappedType);
    }
    setSelectedSkill(skill.id);
    setSelectedStyle('');
  };

  const handleGallerySkillGenerate = (skill: SkillInfo) => {
    setSelectedSkill(skill.id);
    const od = skill.od_metadata;
    if (od?.mode) {
      const modeMap: Record<string, string> = {
        prototype: 'prototype',
        deck: 'slides',
        image: 'infographic',
        video: 'motion',
        review: 'review',
      };
      setSelectedType(modeMap[od.mode] || 'prototype');
    }
    if (od?.example_prompt) {
      setInputPrompt(od.example_prompt);
    }
    setShowNewProject(true);
    setActiveTab('projects');
  };

  const getTypeIcon = (type: string) => DESIGN_TYPES.find(t => t.id === type)?.icon || Sparkles;
  const getTypeColor = (type: string) => DESIGN_TYPES.find(t => t.id === type)?.color || '#8B5CF6';

  if (liveMode) {
    return (
      <div className="flex-1 h-full bg-deepseek-bg flex flex-col">
        <div className="flex items-center justify-between px-4 py-3 border-b border-deepseek-border bg-deepseek-surface flex-shrink-0">
          <div className="flex items-center gap-3">
            <button onClick={() => { setLiveMode(false); setActiveTab('projects'); }} className="flex items-center gap-1.5 text-deepseek-textSecondary hover:text-deepseek-text transition-colors">
              <ArrowLeft size={16} />
              <span className="text-[14px]">{t('designPage.back')}</span>
            </button>
            <div className="h-4 w-px bg-deepseek-border" />
            <h2 className="text-[14px] font-medium text-deepseek-text">{t('designPage.tabLive')}</h2>
          </div>
          <div className="flex items-center gap-2">
            <button
              onClick={() => canvasRef.current?.sendMessage({ type: 'reset', payload: {} })}
              className="px-3 py-1.5 text-[13px] font-medium text-deepseek-textSecondary hover:text-deepseek-text flex items-center gap-1.5 transition-colors"
            >
              <Download size={14} />
              Export
            </button>
          </div>
        </div>

        <div className="flex-1 flex overflow-hidden">
          <div className="w-[260px] flex-shrink-0 border-r border-deepseek-border bg-deepseek-surface overflow-hidden">
            <DesignPanel
              canvasRef={canvasRef}
              onSave={handleSaveDesign}
              onApply={handleApplyDesign}
              savedDesigns={savedDesigns}
              onLoadDesign={handleLoadDesign}
              onDeleteDesign={handleDeleteDesign}
            />
          </div>

          <div className="flex-1 bg-deepseek-bg p-4">
            <div className="w-full h-full rounded-xl border border-deepseek-border overflow-hidden bg-white shadow-sm">
              <DesignCanvas ref={canvasRef} />
            </div>
          </div>
        </div>
      </div>
    );
  }

  if (remotionMode) {
    return (
      <div className="flex-1 h-full bg-deepseek-bg flex flex-col">
        <div className="flex items-center justify-between px-4 py-3 border-b border-deepseek-border bg-deepseek-surface flex-shrink-0">
          <div className="flex items-center gap-3">
            <button onClick={() => { setRemotionMode(false); setPreviewProject(null); }} className="flex items-center gap-1.5 text-deepseek-textSecondary hover:text-deepseek-text transition-colors">
              <ArrowLeft size={16} />
              <span className="text-[14px]">{t('designPage.backToDesign')}</span>
            </button>
            <div className="h-4 w-px bg-deepseek-border" />
            <div className="flex items-center gap-2">
              <div className="w-5 h-5 rounded flex items-center justify-center bg-accent-subtle">
                <Video size={12} className="text-accent-text" />
              </div>
              <h2 className="text-[14px] font-medium text-deepseek-text">{t('designPage.remotionTitle')}</h2>
            </div>
          </div>
        </div>
        <RemotionMotionPanel
          initialPrompt={lastMotionPrompt}
          onRenderComplete={(outputPath) => {
            console.log('[Design] Remotion render complete:', outputPath);
          }}
          onOpenInStudio={(projectPath) => {
            console.log('[Design] Remotion Studio opened for:', projectPath);
          }}
        />
      </div>
    );
  }

  if (previewProject) {
    const isMotionProject = previewProject.type === 'motion';

    return (
      <div className="flex-1 h-full bg-deepseek-bg flex flex-col">
        <div className="flex items-center justify-between px-4 py-3 border-b border-deepseek-border bg-deepseek-surface flex-shrink-0">
          <div className="flex items-center gap-3">
            <button onClick={() => setPreviewProject(null)} className="flex items-center gap-1.5 text-deepseek-textSecondary hover:text-deepseek-text transition-colors">
              <ArrowLeft size={16} />
              <span className="text-[14px]">{t('designPage.back')}</span>
            </button>
            <div className="h-4 w-px bg-deepseek-border" />
            <h2 className="text-[14px] font-medium text-deepseek-text">{previewProject.title}</h2>
          </div>
          <div className="flex items-center gap-2">
            {isMotionProject && (
              <button
                onClick={() => setRemotionMode(true)}
                className="btn btn-secondary btn-sm"
              >
                <Video size={14} />
                {t('designPage.openRemotion')}
              </button>
            )}
            <button
              onClick={() => { setLiveMode(true); setActiveTab('live'); }}
              className="px-3 py-1.5 text-[13px] font-medium bg-deepseek-accent text-white rounded-md flex items-center gap-1.5 hover:opacity-90 transition-opacity"
            >
              <Palette size={14} />
              {t('designPage.tabLive')}
            </button>
            <button className="px-3 py-1.5 text-[13px] font-medium text-deepseek-textSecondary hover:text-deepseek-text flex items-center gap-1.5 transition-colors">
              <Download size={14} />
              Export
            </button>
            <button className="px-3 py-1.5 text-[13px] font-medium text-deepseek-textSecondary hover:text-deepseek-text flex items-center gap-1.5 transition-colors">
              <ExternalLink size={14} />
              Open in Browser
            </button>
          </div>
        </div>

        <div className="flex-1 bg-deepseek-bg p-4">
          {isMotionProject ? (
            <div className="w-full h-full rounded-xl border border-deepseek-border overflow-hidden bg-white">
              <RemotionMotionPanel
                initialPrompt={previewProject.prompt}
                onRenderComplete={(outputPath) => {
                  console.log('[Design] Remotion render complete:', outputPath);
                }}
                onOpenInStudio={(projectPath) => {
                  console.log('[Design] Remotion Studio opened for:', projectPath);
                }}
              />
            </div>
          ) : (
            <LivePreviewPanel
              key={previewProject.id}
              projectId={previewProject.id}
              initialPrompt={previewProject.prompt}
              designType={(previewProject.type === 'review' ? 'review' : previewProject.type === 'slides' ? 'slides' : previewProject.type === 'infographic' ? 'infographic' : 'prototype')}
              initialStyle={selectedStyle}
              onBack={() => setPreviewProject(null)}
              onSave={(content) => {
                handleSaveDesign(previewProject.title, content);
              }}
            />
          )}
        </div>
      </div>
    );
  }

  const closeForm = () => { setShowNewProject(false); setInputPrompt(''); setSelectedType(''); setSelectedStyle(''); setSelectedSkill(''); };
  const statusTone = (status: DesignProject['status']) => status === 'completed' ? 'bg-success-subtle text-success' : status === 'generating' ? 'bg-warning-subtle text-warning' : status === 'failed' ? 'bg-danger-subtle text-danger' : 'bg-deepseek-hover text-deepseek-textSecondary';
  const statusLabel = (status: DesignProject['status']) => t(`designPage.status${status.charAt(0).toUpperCase()}${status.slice(1)}`);

  return (
    <div className="flex-1 h-full bg-deepseek-bg overflow-y-auto">
      <div className="max-w-[900px] mx-auto px-4 py-8 md:px-8 md:py-12">
        <button onClick={() => navigate('/')} className="mb-5 flex items-center gap-1.5 text-[13px] text-deepseek-textSecondary transition-colors hover:text-deepseek-text">
          <ArrowLeft size={15} />{t('designPage.back')}
        </button>

        <div className="mb-5 flex flex-wrap items-end justify-between gap-3">
          <div className="min-w-0">
            <h1 className="page-title">{t('designPage.title')}</h1>
            <p className="page-subtitle mt-1">{t('designPage.subtitle')}</p>
          </div>
          <div className="flex items-center gap-2">
            <button onClick={() => { setSelectedType('motion'); setRemotionMode(true); }} className="btn btn-secondary">
              <Video size={15} />{t('designPage.remotion')}
            </button>
            <button onClick={() => { setShowNewProject(true); setActiveTab('projects'); }} className="btn btn-primary">
              <Plus size={15} />{t('designPage.newDesign')}
            </button>
          </div>
        </div>

        <div role="tablist" className="segmented mb-6 inline-flex">
          <button role="tab" aria-selected={activeTab === 'projects'} onClick={() => setActiveTab('projects')} className="segmented-item">{t('designPage.tabProjects')}</button>
          <button role="tab" aria-selected={activeTab === 'gallery'} onClick={() => setActiveTab('gallery')} className="segmented-item"><Grid3X3 size={13} />{t('designPage.tabGallery')}</button>
          <button role="tab" aria-selected={activeTab === 'live'} onClick={() => { setLiveMode(true); setActiveTab('live'); }} className="segmented-item"><Palette size={13} />{t('designPage.tabLive')}</button>
        </div>

        {activeTab === 'gallery' ? (
          <SkillGallery onSkillSelect={handleGallerySkillSelect} onGenerateWithSkill={handleGallerySkillGenerate} />
        ) : (
          <>
            {showNewProject && (
          <div className="surface-card mb-8 p-5">
            <div className="flex items-center justify-between mb-4">
              <h3 className="text-[15px] font-semibold text-deepseek-text">{t('designPage.createTitle')}</h3>
              <button onClick={closeForm} aria-label={t('designPage.cancel')} className="btn-icon">
                <X size={16} />
              </button>
            </div>

            <div className="mb-5">
              <label className="block text-[13px] text-deepseek-textSecondary mb-2">{t('designPage.type')}</label>
              <div className="grid grid-cols-2 md:grid-cols-3 gap-2">
                {DESIGN_TYPES.map(type => {
                  const Icon = type.icon;
                  return (
                    <button key={type.id} onClick={() => setSelectedType(type.id)} aria-pressed={selectedType === type.id} className={`flex items-center gap-2.5 p-3 rounded-lg border transition-colors text-left ${selectedType === type.id ? 'border-accent bg-accent-subtle' : 'border-deepseek-border hover:border-deepseek-borderStrong'}`}>
                      <div className="w-8 h-8 rounded-lg flex items-center justify-center flex-shrink-0" style={{ backgroundColor: type.color + '20' }}>
                        <Icon size={16} style={{ color: type.color }} />
                      </div>
                      <div>
                        <p className="text-[13px] font-medium text-deepseek-text">{typeLabel(type.id)}</p>
                        <p className="text-[11px] text-deepseek-textSecondary">{t(`designPage.type_${type.id}_desc`)}</p>
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>

            <div className="mb-5">
              <label className="block text-[13px] text-deepseek-textSecondary mb-2">{t('designPage.style')}</label>
              <div className="flex flex-wrap gap-2">
                {DESIGN_STYLES.map(style => (
                  <button key={style.id} onClick={() => setSelectedStyle(style.id === selectedStyle ? '' : style.id)} className={`px-3 py-1.5 rounded-lg text-[12px] font-medium transition-colors ${selectedStyle === style.id ? 'bg-accent text-accent-on' : 'bg-deepseek-hover text-deepseek-textSecondary hover:text-deepseek-text'}`}>
                    {t(`designPage.style_${style.id}`)}
                  </button>
                ))}
              </div>
            </div>

            {designSkills.length > 0 && (
              <div className="mb-5">
                <label className="block text-[13px] text-deepseek-textSecondary mb-2">{t('designPage.skill')}</label>
                <div className="flex flex-wrap gap-2">
                  {designSkills.map(skill => (
                    <button key={skill.id} onClick={() => setSelectedSkill(skill.id === selectedSkill ? '' : skill.id)} className={`px-3 py-1.5 rounded-lg text-[12px] font-medium transition-colors ${selectedSkill === skill.id ? 'bg-accent text-accent-on' : 'bg-deepseek-hover text-deepseek-textSecondary hover:text-deepseek-text'}`}>
                      {skill.name}
                    </button>
                  ))}
                </div>
              </div>
            )}

            <div className="mb-4">
              <label className="block text-[13px] text-deepseek-textSecondary mb-1.5">{t('designPage.prompt')}</label>
              <div className="relative">
                <textarea value={inputPrompt} onChange={(e) => setInputPrompt(e.target.value)} placeholder={t('designPage.promptPlaceholder')} className="field-control h-auto resize-none py-2.5 pb-7" rows={3} onKeyDown={(e) => { if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) handleGenerate(); }} />
                <div className="absolute bottom-2 right-2 text-[11px] text-deepseek-textSecondary">{t('designPage.sendHint')}</div>
              </div>
            </div>

            {selectedType && (
              <div className="mb-4">
                <label className="block text-[12px] text-deepseek-textSecondary mb-1.5">{t('designPage.examples')}</label>
                <div className="flex flex-wrap gap-2">
                  {[1, 2].map(i => t(`designPage.type_${selectedType}_ex${i}`)).map((ex, i) => (
                    <button key={i} onClick={() => setInputPrompt(ex)} className="px-2.5 py-1 bg-deepseek-hover text-deepseek-textSecondary hover:text-deepseek-text rounded-md text-[12px] transition-colors">
                      {ex}
                    </button>
                  ))}
                </div>
              </div>
            )}

            <div className="flex justify-end gap-3">
              <button onClick={closeForm} className="btn btn-secondary">
                {t('designPage.cancel')}
              </button>
              <button onClick={handleGenerate} disabled={generating || !inputPrompt.trim() || !selectedType} className="btn btn-primary">
                {generating ? (<><Loader2 size={14} className="animate-spin" />{t('designPage.generating')}</>) : (<><Sparkles size={14} />{t('designPage.generate')}</>)}
              </button>
            </div>
          </div>
        )}

        {projects.length === 0 ? (
          <div className="flex flex-col items-center justify-center py-20 text-deepseek-textSecondary">
            <div className="w-16 h-16 rounded-2xl bg-deepseek-hover flex items-center justify-center mb-4">
              <Sparkles size={24} className="opacity-40" />
            </div>
            <p className="text-[15px] font-medium text-deepseek-text mb-1">{t('designPage.emptyTitle')}</p>
            <p className="text-[13px] mb-4">{t('designPage.emptyHint')}</p>
            <div className="grid grid-cols-2 md:grid-cols-3 gap-3 mt-6 max-w-[600px]">
              {DESIGN_TYPES.map(type => {
                const Icon = type.icon;
                return (
                  <div key={type.id} className="surface-card p-3 text-center">
                    <div className="w-8 h-8 rounded-lg flex items-center justify-center mx-auto mb-2" style={{ backgroundColor: type.color + '20' }}>
                      <Icon size={16} style={{ color: type.color }} />
                    </div>
                    <p className="text-[13px] font-medium text-deepseek-text">{typeLabel(type.id)}</p>
                    <p className="text-[11px] text-deepseek-textSecondary mt-0.5">{t(`designPage.type_${type.id}_desc`)}</p>
                  </div>
                );
              })}
            </div>
          </div>
        ) : (
          <div className="space-y-3">
            {projects.map(project => {
              const Icon = getTypeIcon(project.type);
              const color = getTypeColor(project.type);
              return (
                <div key={project.id} className="surface-card group flex items-center justify-between p-4 transition-colors hover:bg-deepseek-hover">
                  <div className="flex items-center gap-4">
                    <div className="w-10 h-10 rounded-lg flex items-center justify-center flex-shrink-0" style={{ backgroundColor: color + '20' }}>
                      <Icon size={18} style={{ color }} />
                    </div>
                    <div>
                      <h3 className="text-[14px] font-medium text-deepseek-text">{project.title}</h3>
                      <p className="text-[12px] text-deepseek-textSecondary mt-0.5">
                        {typeLabel(project.type)} · {new Date(project.createdAt).toLocaleDateString(locale)}
                      </p>
                    </div>
                  </div>
                  <div className="flex items-center gap-2">
                    <span className={`rounded-xs px-1.5 py-px text-[11px] font-medium ${statusTone(project.status)}`}>
                      {statusLabel(project.status)}
                    </span>
                    {project.status === 'completed' && (
                      <button onClick={() => handlePreview(project)} className="btn btn-ghost btn-sm">
                        <Play size={12} />
                        {t('designPage.preview')}
                      </button>
                    )}
                    <button onClick={() => handleDeleteProject(project.id)} aria-label={t('designPage.delete')} title={t('designPage.delete')} className="btn-icon btn-icon-danger opacity-0 group-hover:opacity-100 focus-visible:opacity-100">
                      <Trash2 size={14} />
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
          </>
        )}
      </div>
    </div>
  );
};

export default DesignPage;

function extractHtml(fullDoc: string): string {
  const rootMatch = fullDoc.match(/id="design-canvas-root">([\s\S]*?)<\/div>\s*(?:<script|<style|$)/);
  if (rootMatch) return rootMatch[1].trim();
  const bodyMatch = fullDoc.match(/<body[^>]*>([\s\S]*?)<\/body>/i);
  if (bodyMatch) return bodyMatch[1].trim();
  return fullDoc;
}
