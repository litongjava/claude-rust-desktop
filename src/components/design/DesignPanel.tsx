import { useI18n } from '../../hooks/useI18n';
import React, { useState, useRef, useCallback } from 'react';
import {
  Box, Type, Palette, Layout, Plus, Trash2, Save,
  Download, Upload, Eye, RefreshCw, Layers, Copy, Check,
  RotateCcw
} from 'lucide-react';
import type { DesignCanvasRef } from './DesignCanvas';
import { copyToClipboard } from '../../utils/clipboard';

interface DesignPanelProps {
  canvasRef: React.RefObject<DesignCanvasRef | null>;
  onSave: (name: string, content: string) => void;
  onApply: (content: string) => void;
  savedDesigns: SavedDesign[];
  onLoadDesign: (design: SavedDesign) => void;
  onDeleteDesign: (id: string) => void;
}

export interface SavedDesign {
  id: string;
  name: string;
  content: string;
  createdAt: number;
  thumbnail?: string;
}

type PanelTab = 'components' | 'styles' | 'layout' | 'settings';

const COMPONENT_CATEGORIES = [
  {
    id: 'basic',
    items: [
      { id: 'button', icon: '▢' },
      { id: 'input', icon: '✎' },
      { id: 'heading', icon: 'H' },
      { id: 'paragraph', icon: '¶' },
      { id: 'divider', icon: '—' },
    ],
  },
  {
    id: 'composite',
    items: [
      { id: 'card', icon: '▣' },
      { id: 'badge', icon: '◉' },
      { id: 'avatar', icon: '◎' },
      { id: 'image', icon: '▨' },
      { id: 'grid', icon: '⊞' },
    ],
  },
  {
    id: 'sections',
    items: [
      { id: 'navbar', icon: '≡' },
      { id: 'hero', icon: '★' },
    ],
  },
];

const STYLE_PRESETS = [
  { id: 'modern', colors: { primary: '#3B82F6', background: '#ffffff', text: '#1f2937' }, typography: { fontFamily: '-apple-system, BlinkMacSystemFont, sans-serif', fontSize: 14, headingSize: 24 } },
  { id: 'elegant', colors: { primary: '#8B5CF6', background: '#1a1a2e', text: '#e5e7eb' }, typography: { fontFamily: 'Georgia, serif', fontSize: 15, headingSize: 28 } },
  { id: 'minimal', colors: { primary: '#111827', background: '#ffffff', text: '#374151' }, typography: { fontFamily: '-apple-system, sans-serif', fontSize: 16, headingSize: 20 } },
  { id: 'playful', colors: { primary: '#EC4899', background: '#fdf2f8', text: '#831843' }, typography: { fontFamily: "'Segoe UI', sans-serif", fontSize: 14, headingSize: 26 } },
  { id: 'corporate', colors: { primary: '#2563EB', background: '#f8fafc', text: '#334155' }, typography: { fontFamily: 'Arial, sans-serif', fontSize: 14, headingSize: 22 } },
];

const LAYOUT_OPTIONS = ['flex_row', 'flex_col', 'grid_2', 'grid_3', 'centered', 'sidebar'];

const FONT_FAMILIES = [
  '-apple-system, BlinkMacSystemFont, sans-serif',
  'Georgia, "Times New Roman", serif',
  "'Segoe UI', Roboto, sans-serif",
  'Arial, Helvetica, sans-serif',
  "'Courier New', monospace",
];

const DesignPanel: React.FC<DesignPanelProps> = ({
  canvasRef,
  onSave,
  onApply,
  savedDesigns,
  onLoadDesign,
  onDeleteDesign,
}) => {
  const { t, locale } = useI18n();
  const [activeTab, setActiveTab] = useState<PanelTab>('components');
  const [copied, setCopied] = useState(false);
  const [saveName, setSaveName] = useState('');
  const [showSaveDialog, setShowSaveDialog] = useState(false);

  const [styleConfig, setStyleConfig] = useState({
    colors: { primary: '#3B82F6', background: '#ffffff', text: '#1f2937' },
    typography: { fontFamily: '-apple-system, BlinkMacSystemFont, sans-serif', fontSize: 14, headingSize: 24 },
    spacing: { padding: 24 },
    borderRadius: 8,
    shadow: { x: 0, y: 1, blur: 3, spread: 0, color: 'rgba(0,0,0,0.1)' },
  });

  const sendCanvas = useCallback((type: string, payload: any) => {
    canvasRef.current?.sendMessage({ type, payload } as any);
  }, [canvasRef]);

  const insertComponent = (componentId: string) => {
    sendCanvas('insert_component', { name: componentId });
  };

  const applyStylePreset = (presetId: string) => {
    const preset = STYLE_PRESETS.find(p => p.id === presetId);
    if (!preset) return;
    const style = { ...preset, name: t(`designSkills.panel.presets.${preset.id}`) };
    setStyleConfig(prev => ({ ...prev, ...style }));
    sendCanvas('update_style', style);
  };

  const applyLayout = (layoutId: string) => {
    sendCanvas('apply_layout', { name: layoutId });
  };

  const updateColor = (key: string, value: string) => {
    setStyleConfig(prev => {
      const next = { ...prev, colors: { ...prev.colors, [key]: value } };
      sendCanvas('update_style', { colors: next.colors });
      return next;
    });
  };

  const updateTypography = (key: string, value: string | number) => {
    setStyleConfig(prev => {
      const next = { ...prev, typography: { ...prev.typography, [key]: value } };
      sendCanvas('update_style', { typography: next.typography });
      return next;
    });
  };

  const updateSpacing = (value: number) => {
    setStyleConfig(prev => {
      const next = { ...prev, spacing: { padding: value } };
      sendCanvas('update_style', { spacing: next.spacing });
      return next;
    });
  };

  const updateBorderRadius = (value: number) => {
    setStyleConfig(prev => {
      const next = { ...prev, borderRadius: value };
      sendCanvas('update_style', { borderRadius: value });
      return next;
    });
  };

  const resetCanvas = () => {
    sendCanvas('reset', {});
    setStyleConfig({
      colors: { primary: '#3B82F6', background: '#ffffff', text: '#1f2937' },
      typography: { fontFamily: '-apple-system, BlinkMacSystemFont, sans-serif', fontSize: 14, headingSize: 24 },
      spacing: { padding: 24 },
      borderRadius: 8,
      shadow: { x: 0, y: 1, blur: 3, spread: 0, color: 'rgba(0,0,0,0.1)' },
    });
  };

  const handleCopyState = async () => {
    if (canvasRef.current) {
      const content = canvasRef.current.getPreviewContent();
      if (!(await copyToClipboard(JSON.stringify({ styleConfig, content })))) return;
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    }
  };

  const handleSave = () => {
    if (!saveName.trim() || !canvasRef.current) return;
    const content = canvasRef.current.getPreviewContent();
    onSave(saveName.trim(), content);
    setSaveName('');
    setShowSaveDialog(false);
  };

  const tabs = [
    { id: 'components' as PanelTab, icon: Box },
    { id: 'styles' as PanelTab, icon: Palette },
    { id: 'layout' as PanelTab, icon: Layout },
    { id: 'settings' as PanelTab, icon: Save },
  ];

  return (
    <div className="flex flex-col h-full bg-deepseek-surface border-r border-deepseek-border">
      <div className="flex-shrink-0 px-3 py-2 border-b border-deepseek-border">
        <h3 className="text-[13px] font-semibold text-deepseek-text flex items-center gap-2">
          <Layers size={14} />
          {t('designSkills.panel.title')}
        </h3>
      </div>

      <div className="flex border-b border-deepseek-border flex-shrink-0">
        {tabs.map(tab => (
          <button
            key={tab.id}
            onClick={() => setActiveTab(tab.id)}
            className={`flex-1 flex items-center justify-center gap-1.5 py-2 text-[12px] font-medium transition-colors ${
              activeTab === tab.id
                ? 'text-deepseek-accent border-b-2 border-deepseek-accent -mb-[1px]'
                : 'text-deepseek-textSecondary hover:text-deepseek-text'
            }`}
          >
            <tab.icon size={13} />
            {t(`designSkills.panel.tabs.${tab.id}`)}
          </button>
        ))}
      </div>

      <div className="flex-1 overflow-y-auto">
        {activeTab === 'components' && (
          <div className="p-3 space-y-4">
            {COMPONENT_CATEGORIES.map(cat => (
              <div key={cat.id}>
                <h4 className="text-[11px] font-semibold text-deepseek-textSecondary uppercase tracking-wider mb-2">
                  {t(`designSkills.panel.categories.${cat.id}`)}
                </h4>
                <div className="grid grid-cols-2 gap-1.5">
                  {cat.items.map(item => (
                    <button
                      key={item.id}
                      onClick={() => insertComponent(item.id)}
                      className="btn btn-secondary justify-start text-[12px]"
                    >
                      <span aria-hidden="true" className="text-[14px] w-5 text-center">{item.icon}</span>
                      {t(`designSkills.panel.components.${item.id}`)}
                    </button>
                  ))}
                </div>
              </div>
            ))}
          </div>
        )}

        {activeTab === 'styles' && (
          <div className="p-3 space-y-4">
            <div>
              <h4 className="text-[11px] font-semibold text-deepseek-textSecondary uppercase tracking-wider mb-2">
                {t('designSkills.panel.stylePresets')}
              </h4>
              <div className="space-y-1">
                {STYLE_PRESETS.map(preset => (
                  <button
                    key={preset.id}
                    onClick={() => applyStylePreset(preset.id)}
                    className="btn btn-secondary w-full justify-start gap-3 text-[12px]"
                  >
                    <div
                      className="w-6 h-6 rounded-full border border-deepseek-border flex-shrink-0"
                      style={{ background: `linear-gradient(135deg, ${preset.colors.primary}, ${preset.colors.background})` }}
                    />
                    <span className="text-deepseek-text">{t(`designSkills.panel.presets.${preset.id}`)}</span>
                  </button>
                ))}
              </div>
            </div>

            <div>
              <h4 className="text-[11px] font-semibold text-deepseek-textSecondary uppercase tracking-wider mb-2">
                {t('designSkills.panel.customColors')}
              </h4>
              <div className="space-y-2">
                {(['primary', 'background', 'text'] as const).map(key => (
                  <div key={key} className="flex items-center gap-2">
                    <label className="text-[12px] text-deepseek-textSecondary w-16 flex-shrink-0">{t(`designSkills.panel.colors.${key}`)}</label>
                    <div className="relative flex-1">
                      <input
                        type="color"
                        aria-label={t(`designSkills.panel.colors.${key}`)}
                        value={styleConfig.colors[key]}
                        onChange={e => updateColor(key, e.target.value)}
                        className="absolute inset-0 w-full h-full opacity-0 cursor-pointer"
                      />
                      <div className="flex items-center gap-2 px-2 py-1 rounded border border-deepseek-border bg-deepseek-bg">
                        <div
                          className="w-4 h-4 rounded-full border border-deepseek-border"
                          style={{ backgroundColor: styleConfig.colors[key] }}
                        />
                        <span className="text-[11px] text-deepseek-textSecondary font-mono">
                          {styleConfig.colors[key]}
                        </span>
                      </div>
                    </div>
                  </div>
                ))}
              </div>
            </div>

            <div>
              <h4 className="text-[11px] font-semibold text-deepseek-textSecondary uppercase tracking-wider mb-2">
                {t('designSkills.panel.typography')}
              </h4>
              <div className="space-y-2">
                <div>
                  <label className="text-[11px] text-deepseek-textSecondary block mb-1">{t('designSkills.panel.font')}</label>
                  <select
                    value={styleConfig.typography.fontFamily}
                    onChange={e => updateTypography('fontFamily', e.target.value)}
                    className="field-control text-[12px]"
                  >
                    {FONT_FAMILIES.map(f => (
                      <option key={f} value={f}>{f.split(',')[0].replace(/'/g, '')}</option>
                    ))}
                  </select>
                </div>
                <div className="flex gap-2">
                  <div className="flex-1">
                    <label className="text-[11px] text-deepseek-textSecondary block mb-1">{t('designSkills.panel.bodySize')}</label>
                    <input
                      type="number"
                      value={styleConfig.typography.fontSize}
                      onChange={e => updateTypography('fontSize', Number(e.target.value))}
                      className="field-control text-[12px]"
                      min={10}
                      max={24}
                    />
                  </div>
                  <div className="flex-1">
                    <label className="text-[11px] text-deepseek-textSecondary block mb-1">{t('designSkills.panel.headingSize')}</label>
                    <input
                      type="number"
                      value={styleConfig.typography.headingSize}
                      onChange={e => updateTypography('headingSize', Number(e.target.value))}
                      className="field-control text-[12px]"
                      min={14}
                      max={48}
                    />
                  </div>
                </div>
              </div>
            </div>

            <div>
              <h4 className="text-[11px] font-semibold text-deepseek-textSecondary uppercase tracking-wider mb-2">
                {t('designSkills.panel.spacing')}
              </h4>
              <div className="space-y-2">
                <div>
                  <label className="text-[11px] text-deepseek-textSecondary block mb-1">
                    {t('designSkills.panel.padding', { size: styleConfig.spacing.padding })}
                  </label>
                  <input
                    type="range"
                    value={styleConfig.spacing.padding}
                    onChange={e => updateSpacing(Number(e.target.value))}
                    className="w-full"
                    min={0}
                    max={80}
                  />
                </div>
                <div>
                  <label className="text-[11px] text-deepseek-textSecondary block mb-1">
                    {t('designSkills.panel.radius', { size: styleConfig.borderRadius })}
                  </label>
                  <input
                    type="range"
                    value={styleConfig.borderRadius}
                    onChange={e => updateBorderRadius(Number(e.target.value))}
                    className="w-full"
                    min={0}
                    max={24}
                  />
                </div>
              </div>
            </div>
          </div>
        )}

        {activeTab === 'layout' && (
          <div className="p-3 space-y-3">
            <h4 className="text-[11px] font-semibold text-deepseek-textSecondary uppercase tracking-wider mb-2">
              {t('designSkills.panel.layoutsTitle')}
            </h4>
            <div className="space-y-1.5">
              {LAYOUT_OPTIONS.map(id => (
                <button
                  key={id}
                  onClick={() => applyLayout(id)}
                  className="btn btn-secondary block h-auto w-full whitespace-normal py-2.5 text-left"
                >
                  <div className="text-[12px] font-medium text-deepseek-text">{t(`designSkills.panel.layouts.${id}.name`)}</div>
                  <div className="text-[11px] text-deepseek-textSecondary mt-0.5">{t(`designSkills.panel.layouts.${id}.hint`)}</div>
                </button>
              ))}
            </div>

            <div className="pt-3 border-t border-deepseek-border">
              <button
                onClick={resetCanvas}
                className="btn btn-secondary w-full text-[12px]"
              >
                <RotateCcw size={13} />
                {t('designSkills.panel.reset')}
              </button>
            </div>
          </div>
        )}

        {activeTab === 'settings' && (
          <div className="p-3 space-y-4">
            <div className="flex gap-2">
              <button
                onClick={handleCopyState}
                className="flex-1 btn btn-secondary text-[12px]"
              >
                {copied ? <Check size={13} className="text-green-500" /> : <Copy size={13} />}
                {copied ? t('customize.copied') : t('designSkills.panel.copyState')}
              </button>
              <button
                onClick={() => canvasRef.current?.reloadPreview()}
                className="btn btn-secondary text-[12px]"
              >
                <RefreshCw size={13} />
                {t('customize.refresh')}
              </button>
            </div>

            <div className="border-t border-deepseek-border pt-3">
              <div className="flex items-center justify-between mb-2">
                <h4 className="text-[11px] font-semibold text-deepseek-textSecondary uppercase tracking-wider">
                  {t('designSkills.panel.savedCount', { count: savedDesigns.length })}
                </h4>
              </div>

              {savedDesigns.length === 0 ? (
                <p className="text-[12px] text-deepseek-textSecondary/60 py-3 text-center">
                  {t('designSkills.panel.empty')}
                </p>
              ) : (
                <div className="space-y-1.5 max-h-48 overflow-y-auto">
                  {savedDesigns.map(design => (
                    <div
                      key={design.id}
                      className="flex items-center gap-2 px-2 py-1.5 rounded hover:bg-deepseek-hover group"
                    >
                      <div className="flex-1 min-w-0">
                        <div className="text-[12px] text-deepseek-text truncate">{design.name}</div>
                        <div className="text-[10px] text-deepseek-textSecondary">
                          {new Date(design.createdAt).toLocaleDateString(locale)}
                        </div>
                      </div>
                      <button
                        onClick={() => onLoadDesign(design)}
                        className="p-1 text-deepseek-textSecondary hover:text-deepseek-accent opacity-0 group-hover:opacity-100 transition-all"
                        title={t('designSkills.panel.load')}
                      >
                        <Download size={12} />
                      </button>
                      <button
                        onClick={() => onDeleteDesign(design.id)}
                        className="p-1 text-deepseek-textSecondary hover:text-red-500 opacity-0 group-hover:opacity-100 transition-all"
                        title={t('designPage.delete')}
                      >
                        <Trash2 size={12} />
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </div>

            <div className="border-t border-deepseek-border pt-3">
              <button
                onClick={() => setShowSaveDialog(true)}
                className="btn btn-primary w-full text-[12px]"
              >
                <Save size={13} />
                {t('designSkills.panel.saveCurrent')}
              </button>
            </div>

            {showSaveDialog && (
              <div className="border border-deepseek-border rounded-md p-3 bg-deepseek-surface space-y-2">
                <input
                  type="text"
                  value={saveName}
                  onChange={e => setSaveName(e.target.value)}
                  placeholder={t('designSkills.panel.name')}
                  aria-label={t('designSkills.panel.name')}
                  className="field-control text-[12px]"
                  autoFocus
                  onKeyDown={e => e.key === 'Enter' && handleSave()}
                />
                <div className="flex gap-2">
                  <button
                    onClick={handleSave}
                    className="btn btn-primary flex-1 text-[12px]"
                  >
                    {t('designSkills.panel.save')}
                  </button>
                  <button
                    onClick={() => setShowSaveDialog(false)}
                    className="btn btn-secondary text-[12px]"
                  >
                    {t('common.cancel')}
                  </button>
                </div>
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
};

export default DesignPanel;