import React from 'react';
import {
  Monitor,
  Smartphone,
  FileText,
  Video,
  Music,
  Palette,
  Eye,
  Zap,
  Star,
  ArrowRight,
} from 'lucide-react';
import type { SkillInfo } from '../../services/previewService';

import { useI18n } from '../../hooks/useI18n';
import { modeLabelKeys, scenarioLabelKeys } from './skillLabelKeys';

interface SkillCardProps {
  skill: SkillInfo;
  isSelected: boolean;
  onSelect: (skill: SkillInfo) => void;
  onViewDetail: (skill: SkillInfo) => void;
}

const MODE_ICONS: Record<string, React.ElementType> = {
  prototype: Monitor, deck: FileText, image: Palette, video: Video, audio: Music, review: Eye,
};

const FIDELITIES = ['high-fidelity', 'medium-fidelity', 'low-fidelity'];

const SkillCard: React.FC<SkillCardProps> = ({ skill, isSelected, onSelect, onViewDetail }) => {
  const { t } = useI18n();
  const od = skill.od_metadata;
  const mode = od?.mode && modeLabelKeys[od.mode] ? od.mode : 'prototype';
  const ModeIcon = MODE_ICONS[mode];

  return (
    <div
      className={`relative surface-card rounded-xl transition-all duration-200 cursor-pointer group overflow-hidden ${
        isSelected
          ? 'border-deepseek-accent ring-1 ring-deepseek-accent/30 shadow-lg'
          : 'border-deepseek-border hover:border-deepseek-textSecondary/40 hover:shadow-md'
      }`}
      onClick={() => onSelect(skill)}
    >
      {od?.featured && od.featured >= 1 && (
        <div className="absolute top-2 right-2 flex items-center gap-1 px-2 py-0.5 bg-amber-500/10 border border-amber-500/20 rounded-full">
          <Star size={10} className="text-amber-400 fill-amber-400" />
          <span className="text-[10px] font-semibold text-amber-400">{t('designSkills.featured')}</span>
        </div>
      )}

      <div className="p-4">
        <div className="flex items-start gap-3 mb-3">
          <div
            className="w-10 h-10 rounded-lg flex items-center justify-center flex-shrink-0 bg-deepseek-hover text-deepseek-accent"
          >
            <ModeIcon size={20} />
          </div>
          <div className="min-w-0 flex-1">
            <h3 className="text-[14px] font-semibold text-deepseek-text truncate">
              {skill.name}
            </h3>
            <p className="text-[12px] text-deepseek-textSecondary mt-0.5 line-clamp-2 leading-relaxed">
              {skill.description}
            </p>
          </div>
        </div>

        <div className="flex flex-wrap gap-1.5 mb-3">
          <span
            className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md text-[10px] font-medium bg-deepseek-hover text-deepseek-accent"
          >
            {t(modeLabelKeys[mode])}
          </span>
          {od?.fidelity && FIDELITIES.includes(od.fidelity) && (
            <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md text-[10px] font-medium bg-deepseek-hover text-deepseek-textSecondary">
              <Zap size={10} />
              {t(`designSkills.fidelity.${od.fidelity}`)}
            </span>
          )}
          {od?.platform && (
            <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md text-[10px] font-medium bg-deepseek-hover text-deepseek-textSecondary">
              {od.platform === 'mobile' ? <Smartphone size={10} /> : <Monitor size={10} />}
              {t(od.platform === 'mobile' ? 'designSkills.platform.mobile' : 'designSkills.platform.desktop')}
            </span>
          )}
          {od?.scenario && scenarioLabelKeys[od.scenario] && (
            <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md text-[10px] font-medium bg-deepseek-hover text-deepseek-textSecondary">
              {t(scenarioLabelKeys[od.scenario])}
            </span>
          )}
        </div>

        <div className="flex items-center justify-between pt-2 border-t border-deepseek-border">
          <button
            onClick={(e) => {
              e.stopPropagation();
              onViewDetail(skill);
            }}
            className="btn btn-secondary btn-sm text-[11px]"
          >
            {t('adminPages.upgrade.details')}
          </button>
          <button
            onClick={(e) => {
              e.stopPropagation();
              onSelect(skill);
            }}
            className={`btn btn-sm text-[12px] ${isSelected ? 'btn-primary' : 'btn-secondary'}`}
          >
            {t(isSelected ? 'languagePicker.selected' : 'designSkills.card.select')}
            <ArrowRight size={12} />
          </button>
        </div>
      </div>
    </div>
  );
};

export default SkillCard;