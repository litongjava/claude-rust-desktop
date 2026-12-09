import React, { useState, useRef, useEffect, useCallback } from 'react';
import {
  Send, Loader2, Monitor, Smartphone, Eye, Sparkles,
  Palette, FileText, Zap, Square, Wand2, Code, RefreshCw,
} from 'lucide-react';
import {
  generateDesignCode,
  extractStreamingHtml,
  DESIGN_STYLES,
  type DesignType,
} from '../services/designGenerationService';
import DesignCanvas, { type DesignCanvasRef } from './design/DesignCanvas';
import { getProviders } from '../api';
import { useChatStore } from '../stores/useChatStore';
import { modelKey } from '../utils/modelConfig';
import { useI18n } from '../hooks/useI18n';

// ━━━━━━━━━━━━━━━━━ Types ━━━━━━━━━━━━━━━━━

interface LivePreviewPanelProps {
  projectId: string;
  initialPrompt: string;
  designType: DesignType;
  initialStyle?: string;
  onSave?: (content: string) => void;
  onBack?: () => void;
  /** A page generated earlier for this project, shown until a new one replaces it. */
  initialHtml?: string;
  /** Reports each generation's outcome so the project list shows the real state. */
  onResult?: (result: { status: 'draft' | 'generating' | 'completed' | 'failed'; html?: string }) => void;
}

const DESIGN_TYPE_LABELS: Record<DesignType, { key: string; icon: React.FC<{ size?: number; className?: string }> }> = {
  prototype: { key: 'livePreview.typePrototype', icon: Smartphone },
  slides: { key: 'livePreview.typeSlides', icon: FileText },
  infographic: { key: 'livePreview.typeInfographic', icon: Palette },
  review: { key: 'livePreview.typeReview', icon: Eye },
};

// ━━━━━━━━━━━━━━━━━ COMPONENT ━━━━━━━━━━━━━━━━━

const LivePreviewPanel: React.FC<LivePreviewPanelProps> = ({
  projectId,
  initialPrompt,
  designType,
  initialStyle,
  onSave,
  onBack,
  initialHtml,
  onResult,
}) => {
  const { t } = useI18n();
  const canvasRef = useRef<DesignCanvasRef>(null);
  const abortRef = useRef<AbortController | null>(null);
  const [prompt, setPrompt] = useState(initialPrompt);
  const [generating, setGenerating] = useState(false);
  const [streamingText, setStreamingText] = useState('');
  const [generatedHtml, setGeneratedHtml] = useState<string | null>(initialHtml || null);
  const [error, setError] = useState<string | null>(null);
  // Generation uses the models configured for chat, starting from the composer's choice.
  const composerModel = useChatStore(s => s.currentModel);
  const [model, setModel] = useState(composerModel);
  const [groups, setGroups] = useState<Array<{ provider: string; options: Array<{ key: string; label: string }> }>>([]);
  const models = groups.flatMap(group => group.options);
  useEffect(() => {
    let live = true;
    getProviders().then(providers => {
      if (!live) return;
      const enabled = providers.filter(provider => provider.enabled);
      const next = enabled.map(provider => ({
        provider: provider.name || provider.id,
        options: provider.models.filter(m => m.enabled !== false).map(m => ({ key: modelKey(provider.id, m.id), label: m.name || m.id })),
      })).filter(group => group.options.length > 0);
      const keys = next.flatMap(group => group.options.map(option => option.key));
      const providerDefault = enabled.find(provider => provider.defaultModel && keys.includes(modelKey(provider.id, provider.defaultModel)));
      const preferred = [composerModel, localStorage.getItem('default_model') || '', providerDefault ? modelKey(providerDefault.id, providerDefault.defaultModel!) : ''];
      setGroups(next);
      setModel(current => [current, ...preferred].find(key => key && keys.includes(key)) || keys[0] || '');
    }).catch(() => {});
    return () => { live = false; abortRef.current?.abort(); };
  }, []);
  const [selectedStyle, setSelectedStyle] = useState(initialStyle || '');
  const [lastInjectedLength, setLastInjectedLength] = useState(0);

  // Show the project's earlier page once the canvas frame has loaded.
  useEffect(() => {
    if (!initialHtml) return;
    const timer = setTimeout(() => canvasRef.current?.sendMessage({ type: 'set_content', payload: { html: initialHtml } }), 300);
    return () => clearTimeout(timer);
  }, [initialHtml]);

  // Inject HTML into canvas as it streams
  useEffect(() => {
    if (!streamingText || !canvasRef.current) return;

    // Only inject if there's new content since last injection
    if (streamingText.length <= lastInjectedLength + 200) return;

    const html = extractStreamingHtml(streamingText);
    if (html && html.length > 200) {
      canvasRef.current.sendMessage({
        type: 'set_content',
        payload: { html },
      });
      setLastInjectedLength(streamingText.length);
    }
  }, [streamingText, lastInjectedLength]);

  const handleGenerate = async () => {
    if (!prompt.trim() || !model) return;
    const controller = new AbortController();
    abortRef.current = controller;
    const previousHtml = generatedHtml;
    onResult?.({ status: 'generating' });
    setGenerating(true);
    setError(null);
    setStreamingText('');
    setGeneratedHtml(null);
    setLastInjectedLength(0);

    const styleDesc = selectedStyle
      ? DESIGN_STYLES.find(s => s.id === selectedStyle)?.desc
      : undefined;

    const result = await generateDesignCode(
      prompt.trim(),
      designType,
      styleDesc,
      model,
      (streaming) => {
        if (!controller.signal.aborted) setStreamingText(streaming);
      },
      controller.signal,
    );

    if (abortRef.current === controller) abortRef.current = null;
    setGenerating(false);

    if (!result.success) {
      if (result.code === 'cancelled') onResult?.(previousHtml ? { status: 'completed', html: previousHtml } : { status: 'draft' });
      else onResult?.({ status: 'failed' });
      if (result.code !== 'cancelled') setError(result.code === 'no_html' ? t('livePreview.noHtml') : result.error || t('livePreview.failed'));
      return;
    }

    setGeneratedHtml(result.htmlCode || null);
    onResult?.({ status: 'completed', html: result.htmlCode });

    // Inject final HTML into canvas
    if (result.htmlCode && canvasRef.current) {
      setTimeout(() => {
        canvasRef.current?.sendMessage({
          type: 'set_content',
          payload: { html: result.htmlCode! },
        });
      }, 200);
    }
  };

  const handleStop = () => {
    abortRef.current?.abort();
  };

  const info = DESIGN_TYPE_LABELS[designType];
  const InfoIcon = info.icon;

  return (
    <div className="flex-1 h-full flex flex-col bg-deepseek-bg">
      {/* ── Header ── */}
      <div className="flex items-center justify-between px-4 py-3 border-b border-deepseek-border bg-deepseek-surface flex-shrink-0">
        <div className="flex items-center gap-3">
          {onBack && (
            <button type="button" onClick={onBack} className="btn-ghost rounded-md px-2 py-1 text-[13px]">
              {t('livePreview.back')}
            </button>
          )}
          <div className="flex items-center gap-2">
            <div className="w-7 h-7 rounded-lg flex items-center justify-center bg-accent-subtle">
              <InfoIcon size={14} className="text-accent" />
            </div>
            <div>
              <h2 className="text-[14px] font-semibold text-deepseek-text">{t(info.key)}</h2>
              <p className="text-[11px] text-deepseek-textSecondary flex items-center gap-1.5">
                {t('livePreview.subtitle')}
                {generating && (
                  <span className="flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-amber-500/15 border border-amber-500/25">
                    <span className="w-1.5 h-1.5 rounded-full bg-amber-400 animate-ping" />
                    <span className="text-[9px] text-amber-400 font-medium">{t('livePreview.generatingBadge')}</span>
                  </span>
                )}
              </p>
            </div>
          </div>
        </div>

        <div className="flex items-center gap-2">
          <label className="flex items-center gap-2 whitespace-nowrap text-[12px] text-deepseek-textSecondary">
            {t('livePreview.model')}
            <select
              value={model}
              onChange={e => setModel(e.target.value)}
              className="field-control max-w-[16rem] py-1 text-[12px]"
              disabled={generating || models.length === 0}
            >
              {models.length === 0 && <option value="">{t('livePreview.noModels')}</option>}
              {groups.map(group => <optgroup key={group.provider} label={group.provider}>
                {group.options.map(option => <option key={option.key} value={option.key}>{option.label}</option>)}
              </optgroup>)}
            </select>
          </label>
        </div>
      </div>

      {/* ── Main Content: Left Panel + Right Canvas ── */}
      <div className="flex-1 flex overflow-hidden">
        {/* Left panel — prompt + controls + streaming text */}
        <div className="w-[340px] flex-shrink-0 border-r border-deepseek-border bg-deepseek-surface flex flex-col overflow-hidden">
          {/* Prompt area */}
          <div className="p-4 border-b border-deepseek-border flex-shrink-0">
            <label className="block text-[12px] font-medium text-deepseek-textSecondary mb-2">
              {t('livePreview.prompt')}
            </label>
            <textarea
              value={prompt}
              onChange={e => setPrompt(e.target.value)}
              placeholder={t('livePreview.promptPlaceholder')}
              className="field-control h-auto min-h-[5.5rem] resize-none py-2 text-[13px] leading-relaxed"
              rows={3}
              disabled={generating}
              onKeyDown={e => {
                if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
                  handleGenerate();
                }
              }}
            />

            {/* Style selector */}
            <div className="mt-3">
              <label className="block text-[11px] text-deepseek-textSecondary mb-1.5">{t('livePreview.style')}</label>
              <div className="flex flex-wrap gap-1">
                {DESIGN_STYLES.map(style => (
                  <button
                    key={style.id}
                    onClick={() => setSelectedStyle(style.id === selectedStyle ? '' : style.id)}
                    disabled={generating}
                    className={`px-2 py-0.5 rounded text-[11px] transition-colors ${
                      selectedStyle === style.id
                        ? 'bg-accent text-white'
                        : 'bg-deepseek-hover text-deepseek-textSecondary hover:text-deepseek-text'
                    }`}
                  >
                    {style.name}
                  </button>
                ))}
              </div>
            </div>

            {/* Action buttons */}
            <div className="flex gap-2 mt-3">
              <button
                onClick={handleGenerate}
                disabled={generating || !prompt.trim() || !model}
                className="btn btn-primary flex-1"
              >
                {generating ? (
                  <><Loader2 size={14} className="animate-spin" /> {t('livePreview.generating')}</>
                ) : (
                  <><Sparkles size={14} /> {t('livePreview.generate')}</>
                )}
              </button>
              {generating && (
                <button
                  type="button"
                  onClick={handleStop}
                  aria-label={t('livePreview.stop')}
                  title={t('livePreview.stop')}
                  className="btn btn-secondary px-3"
                >
                  <Square size={14} />
                </button>
              )}
            </div>
          </div>

          {/* Error */}
          {error && (
            <div className="mx-4 mt-3 px-3 py-2 bg-danger/10 border border-danger/20 rounded-lg text-[12px] text-danger flex-shrink-0">
              {error}
            </div>
          )}

          {/* Streaming output */}
          <div className="flex-1 overflow-y-auto p-4">
            {streamingText ? (
              <div>
                <div className="flex items-center gap-2 mb-3">
                  <span className={`w-2 h-2 rounded-full ${generating ? 'bg-green-400 animate-pulse' : 'bg-gray-400'}`} />
                  <span className="text-[11px] text-deepseek-textSecondary">
                    {t(generating ? 'livePreview.streaming' : 'livePreview.done')}
                  </span>
                </div>
                <pre className="text-[11px] text-deepseek-text font-mono whitespace-pre-wrap leading-relaxed">
                  {streamingText}
                </pre>
              </div>
            ) : (
              generating ? (
              <div role="status" className="flex flex-col items-center justify-center h-full text-deepseek-textSecondary">
                <Loader2 size={24} className="mb-3 animate-spin text-accent" />
                <p className="text-[13px]">{t('livePreview.waiting')}</p>
                <p className="text-[11px] mt-1 opacity-60">{t('livePreview.waitingHint')}</p>
              </div>
              ) : (
              <div className="flex flex-col items-center justify-center h-full text-deepseek-textSecondary">
                <Wand2 size={28} className="mb-3 opacity-30" />
                <p className="text-[13px]">{t(generatedHtml ? 'livePreview.hasPageTitle' : 'livePreview.emptyTitle')}</p>
                <p className="text-[11px] mt-1 opacity-60">{t(generatedHtml ? 'livePreview.hasPageHint' : 'livePreview.emptyHint')}</p>
              </div>
              )
            )}
          </div>
        </div>

        {/* Right panel — live DesignCanvas with glow during generation */}
        <div className={`flex-1 bg-white p-4 ${generating ? 'preview-generating-border' : ''}`}>
          <div className="w-full h-full rounded-xl border border-deepseek-border overflow-hidden bg-white shadow-sm">
            <DesignCanvas ref={canvasRef} />
          </div>
        </div>
      </div>

      {/* ── Footer ── */}
      <div className="px-4 py-2 border-t border-deepseek-border bg-deepseek-surface flex items-center justify-between flex-shrink-0">
        <span className="text-[11px] text-deepseek-textSecondary">
          {generating ? t('livePreview.generating') : generatedHtml ? t('livePreview.chars', { n: generatedHtml.length.toLocaleString() }) : t('livePreview.ready')}
        </span>
        <div className="flex items-center gap-2">
          {generatedHtml && (
            <>
              <button
                onClick={() => {
                  canvasRef.current?.sendMessage({ type: 'reset', payload: {} });
                  setTimeout(() => {
                    canvasRef.current?.sendMessage({ type: 'set_content', payload: { html: generatedHtml! } });
                  }, 100);
                }}
                className="flex items-center gap-1 px-3 py-1.5 text-[12px] text-deepseek-textSecondary hover:text-deepseek-text bg-deepseek-hover rounded-md transition-colors"
              >
                <RefreshCw size={13} />
                {t('livePreview.resetPreview')}
              </button>
              <button
                onClick={() => onSave?.(generatedHtml!)}
                className="btn btn-primary px-3 py-1.5 text-[12px]"
              >
                <Code size={13} />
                {t('livePreview.save')}
              </button>
            </>
          )}
        </div>
      </div>
    </div>
  );
};

export default LivePreviewPanel;
