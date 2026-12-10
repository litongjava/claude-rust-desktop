import type { ElementType } from 'react';
import { Calendar, Clock, Crown, Gem, Star, Zap } from 'lucide-react';

interface PlanStyle {
  icon: ElementType;
  color: string;
  bg: string;
  border: string;
  badgeKey?: string;
}

// Match the plan names returned by the catalog, independent of the UI language.
export const PLAN_STYLES: Record<string, PlanStyle> = {
  '体验包': { icon: Zap, color: 'text-amber-600 dark:text-amber-400', bg: 'bg-amber-50 dark:bg-amber-900/20', border: 'border-amber-200 dark:border-amber-700', badgeKey: 'adminPages.upgrade.starter' },
  '日卡': { icon: Clock, color: 'text-sky-600 dark:text-sky-400', bg: 'bg-sky-50 dark:bg-sky-900/20', border: 'border-sky-200 dark:border-sky-700' },
  '周卡': { icon: Calendar, color: 'text-violet-600 dark:text-violet-400', bg: 'bg-violet-50 dark:bg-violet-900/20', border: 'border-violet-200 dark:border-violet-700' },
  '基础月卡': { icon: Star, color: 'text-emerald-600 dark:text-emerald-400', bg: 'bg-emerald-50 dark:bg-emerald-900/20', border: 'border-emerald-200 dark:border-emerald-700' },
  '专业月卡': { icon: Crown, color: 'text-blue-600 dark:text-blue-400', bg: 'bg-blue-50 dark:bg-blue-900/20', border: 'border-blue-200 dark:border-blue-700', badgeKey: 'adminPages.upgrade.popular' },
  '尊享月卡': { icon: Gem, color: 'text-purple-600 dark:text-purple-400', bg: 'bg-purple-50 dark:bg-purple-900/20', border: 'border-purple-200 dark:border-purple-700', badgeKey: 'adminPages.upgrade.flagship' },
};
export const DEFAULT_STYLE: PlanStyle = { icon: Star, color: 'text-deepseek-textSecondary', bg: 'bg-deepseek-hover', border: 'border-deepseek-border' };
