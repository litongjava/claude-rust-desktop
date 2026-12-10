import { useI18n } from '../hooks/useI18n';
import React, { useState, useEffect, useRef } from 'react';
import { DEFAULT_STYLE, PLAN_STYLES } from './upgradePlanStyles';
import { Check, X } from 'lucide-react';
import { getPlans, createPaymentOrder, getPaymentStatus, getUserUsage, redeemCode, getUserModels } from '../api';

interface UpgradePlanProps {
  onClose: () => void;
}

interface Plan {
  id: number;
  name: string;
  price: number;
  duration_days: number;
  token_quota: number;
  window_budget: number;
  weekly_budget: number;
  description: string;
}

interface BillingModel {
  id: string;
  name: string;
  enabled: number;
  model_multiplier?: number;
  output_multiplier?: number;
  cache_read_multiplier?: number;
}

interface BillingConfig {
  model_multiplier: number;
  output_multiplier: number;
  cache_read_multiplier: number;
}

const UpgradePlan = ({ onClose }: UpgradePlanProps) => {
  const { t } = useI18n();
  const [plans, setPlans] = useState<Plan[]>([]);
  const [billingModels, setBillingModels] = useState<BillingModel[]>([]);
  const [currentPlanId, setCurrentPlanId] = useState<number | null>(null);
  const [currentPlanPrice, setCurrentPlanPrice] = useState<number | null>(null);
  const [currentPlanQuota, setCurrentPlanQuota] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [detailPlan, setDetailPlan] = useState<Plan | null>(null);
  const [payStep, setPayStep] = useState<'select' | 'paying' | 'success' | 'timeout'>('select');
  const [orderId, setOrderId] = useState('');
  const [payUrl, setPayUrl] = useState('');
  const [qrcodeUrl, setQrcodeUrl] = useState('');
  const [qrcodeError, setQrcodeError] = useState(false);
  const [error, setError] = useState('');
  const [redeemInput, setRedeemInput] = useState('');
  const [redeeming, setRedeeming] = useState(false);
  const [redeemResult, setRedeemResult] = useState<any>(null);
  const [redeemError, setRedeemError] = useState('');
  const pollRef = useRef<ReturnType<typeof setInterval> | null>(null);
  const timeoutRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    Promise.allSettled([getPlans(), getUserUsage(), getUserModels()])
      .then(([plansResult, usageResult, modelsResult]) => {
        const plansData = plansResult.status === 'fulfilled' ? plansResult.value : [];
        const usage = usageResult.status === 'fulfilled' ? usageResult.value : {};
        const modelCatalog = modelsResult.status === 'fulfilled' ? modelsResult.value : {};
        setPlans(Array.isArray(plansData) ? plansData : []);
        setBillingModels(Array.isArray(modelCatalog?.all) ? modelCatalog.all : []);
        if (usage.plan && typeof usage.plan.price === 'number') setCurrentPlanPrice(usage.plan.price);
        if (usage.plan && typeof usage.plan.id === 'number') setCurrentPlanId(usage.plan.id);
        if (usage.plan && Array.isArray(plansData)) {
          const matched = plansData.find((p: Plan) => p.id === usage.plan.id);
          if (matched) setCurrentPlanQuota(matched.token_quota);
        }
        setLoading(false);
      });
    return () => { clearPolling(); };
  }, []);

  const formatPrice = (cents: number) => t('adminPages.dashboard.yuan', { amount: (cents / 100).toFixed(cents % 100 === 0 ? 0 : 1) });

  const formatDays = (count: number) => count === 1 ? t('adminPages.upgrade.oneDay') : t('adminPages.dashboard.days', { count });

  const BASE_PRICE_PER_M = 2.0;
  const AVG_INPUT = 70000;
  const AVG_PREV_INPUT = 55000;
  const AVG_OUTPUT = 3500;
  const CACHE_DISCOUNT = 0.3;
  // Short conversation: simple Q&A
  const SHORT_INPUT = 5000;
  const SHORT_OUTPUT = 1000;

  const resolveConfig = (family: 'opus' | 'sonnet'): BillingConfig => {
    const fallback = family === 'opus'
      ? { model_multiplier: 5.0, output_multiplier: 5.0, cache_read_multiplier: 0.1 }
      : { model_multiplier: 3.0, output_multiplier: 5.0, cache_read_multiplier: 0.1 };
    const enabled = billingModels.filter(m => Number(m.enabled) === 1);
    const exactId = family === 'opus' ? 'claude-opus-4-6' : 'claude-sonnet-4-6';
    const model = enabled.find(m => m.id === exactId) || enabled.find(m => new RegExp(family, 'i').test(m.id));
    if (!model) return fallback;
    return {
      model_multiplier: Number(model.model_multiplier ?? fallback.model_multiplier),
      output_multiplier: Number(model.output_multiplier ?? fallback.output_multiplier),
      cache_read_multiplier: Number(model.cache_read_multiplier ?? fallback.cache_read_multiplier),
    };
  };

  const calcCostPerRound = (config: BillingConfig) => {
    const promptPrice = BASE_PRICE_PER_M * config.model_multiplier;
    const cachedCost = (AVG_PREV_INPUT / 1e6) * promptPrice * CACHE_DISCOUNT;
    const freshCost = ((AVG_INPUT - AVG_PREV_INPUT) / 1e6) * promptPrice;
    const outputCost = (AVG_OUTPUT / 1e6) * promptPrice * config.output_multiplier;
    return cachedCost + freshCost + outputCost;
  };

  const calcShortCostPerRound = (config: BillingConfig) => {
    const promptPrice = BASE_PRICE_PER_M * config.model_multiplier;
    const inputCost = (SHORT_INPUT / 1e6) * promptPrice;
    const outputCost = (SHORT_OUTPUT / 1e6) * promptPrice * config.output_multiplier;
    return inputCost + outputCost;
  };

  const opusCost = calcCostPerRound(resolveConfig('opus'));
  const sonnetCost = calcCostPerRound(resolveConfig('sonnet'));
  const opusShortCost = calcShortCostPerRound(resolveConfig('opus'));
  const sonnetShortCost = calcShortCostPerRound(resolveConfig('sonnet'));

  const estimateRounds = (budget: number, costPerRound: number) => budget > 0 ? Math.floor(budget / costPerRound) : 0;

  const MONTHLY_IDS = [2, 3, 4];
  const isCurrentMonthly = currentPlanId !== null && MONTHLY_IDS.includes(currentPlanId);

  const getUpgradePrice = (plan: Plan) => {
    if (currentPlanPrice === null) return plan.price;
    // Only monthly→monthly upgrades get price difference
    if (isCurrentMonthly && MONTHLY_IDS.includes(plan.id)) {
      return Math.max(plan.price - currentPlanPrice, 0);
    }
    return plan.price;
  };

  // Can this plan be purchased given the current subscription?
  const canPurchase = (plan: Plan) => {
    if (currentPlanId === null) return true; // no active sub
    const isCurrent = currentPlanPrice !== null && plan.price === currentPlanPrice;
    if (isCurrent) return false;
    const isTargetMonthly = MONTHLY_IDS.includes(plan.id);
    if (isCurrentMonthly && isTargetMonthly) {
      // Monthly subscribers can only upgrade to a higher quota.
      if (currentPlanQuota !== null && plan.token_quota <= currentPlanQuota) return false;
      return true;
    }
    if (!isCurrentMonthly) {
      // Short-term subscribers can buy any plan at full price.
      return true;
    }
    // Monthly subscribers cannot buy short-term plans.
    return false;
  };

  // Is this an upgrade (monthly→monthly, pays difference)?
  const isMonthlyUpgrade = (plan: Plan) => {
    return currentPlanId !== null && isCurrentMonthly && MONTHLY_IDS.includes(plan.id)
      && canPurchase(plan);
  };

  const handleBuy = async (plan: Plan) => {
    setDetailPlan(null);
    setError('');
    setPayStep('paying');
    setPayUrl('');
    setQrcodeUrl('');
    setQrcodeError(false);
    try {
      const data = await createPaymentOrder(plan.id, 'alipay');
      setOrderId(data.orderId);
      setDetailPlan(plan);
      if (data.payUrl) setPayUrl(data.payUrl);
      if (data.qrcodeUrl) {
        setQrcodeUrl(data.qrcodeUrl);
      } else {
        throw new Error(t('adminPages.upgrade.missingQr'));
      }
      startPolling(data.orderId);
    } catch (err: any) {
      setError(err?.message || t('adminPages.upgrade.orderError'));
      setPayStep('select');
    }
  };

  const startPolling = (oid: string) => {
    pollRef.current = setInterval(async () => {
      try {
        const status = await getPaymentStatus(oid);
        if (status.status === 'paid') { clearPolling(); setPayStep('success'); }
      } catch {}
    }, 2000);
    timeoutRef.current = setTimeout(() => { clearPolling(); setPayStep('timeout'); }, 5 * 60 * 1000);
  };

  const clearPolling = () => {
    if (pollRef.current) { clearInterval(pollRef.current); pollRef.current = null; }
    if (timeoutRef.current) { clearTimeout(timeoutRef.current); timeoutRef.current = null; }
  };

  const handleRetry = () => {
    setPayStep('select'); setOrderId(''); setPayUrl(''); setQrcodeUrl(''); setQrcodeError(false); setError('');
  };

  const formatRedeemInput = (val: string) => {
    const cleaned = val.replace(/[^a-zA-Z0-9]/g, '').toUpperCase().slice(0, 16);
    const parts = [];
    for (let i = 0; i < cleaned.length; i += 4) parts.push(cleaned.slice(i, i + 4));
    return parts.join('-');
  };

  const handleRedeem = async () => {
    if (!redeemInput) return;
    setRedeeming(true); setRedeemError(''); setRedeemResult(null);
    try {
      const data = await redeemCode(redeemInput);
      setRedeemResult(data); setRedeemInput('');
      setTimeout(() => window.location.reload(), 3000);
    } catch (err: any) {
      setRedeemError(err?.message || t('adminPages.upgrade.redeemError'));
    } finally { setRedeeming(false); }
  };

  if (loading) {
    return <div className="flex-1 flex items-center justify-center h-full bg-deepseek-bg"><div className="text-[14px] text-deepseek-textSecondary">{t('common.loading')}</div></div>;
  }

  // --- Detail modal ---
  const renderDetailModal = (plan: Plan) => {
    const isCurrent = currentPlanPrice !== null && plan.price === currentPlanPrice;
    const purchasable = canPurchase(plan);
    const disabled = isCurrent || !purchasable;
    const isUpgrade = purchasable && isMonthlyUpgrade(plan);
    const hasActiveSub = currentPlanId !== null;
    const blockedBySub = hasActiveSub && !isCurrent && !purchasable;
    const totalUSD = plan.token_quota / 10000;
    const hasWindow = plan.window_budget > 0;
    const hasWeekly = plan.weekly_budget > 0;
    const style = PLAN_STYLES[plan.name] || DEFAULT_STYLE;
    const Icon = style.icon;

    const opusTotal = estimateRounds(totalUSD, opusCost);
    const sonnetTotal = estimateRounds(totalUSD, sonnetCost);
    const opusShortTotal = estimateRounds(totalUSD, opusShortCost);
    const sonnetShortTotal = estimateRounds(totalUSD, sonnetShortCost);
    const opusWindow = hasWindow ? estimateRounds(plan.window_budget, opusCost) : 0;
    const sonnetWindow = hasWindow ? estimateRounds(plan.window_budget, sonnetCost) : 0;
    const opusShortWindow = hasWindow ? estimateRounds(plan.window_budget, opusShortCost) : 0;
    const opusWeekly = hasWeekly ? estimateRounds(plan.weekly_budget, opusCost) : 0;
    const sonnetWeekly = hasWeekly ? estimateRounds(plan.weekly_budget, sonnetCost) : 0;

    return (
      <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40" onClick={() => setDetailPlan(null)}>
        <div className="bg-deepseek-input rounded-2xl w-[460px] max-h-[90vh] overflow-y-auto shadow-xl" onClick={e => e.stopPropagation()}>
          {/* Header */}
          <div className={`flex items-center justify-between px-6 pt-5 pb-4 border-b border-deepseek-border`}>
            <div className="flex items-center gap-3">
              <div className={`w-10 h-10 rounded-xl flex items-center justify-center ${style.bg} ${style.color}`}>
                <Icon size={20} />
              </div>
              <div>
                <h2 className="text-[18px] font-semibold text-deepseek-text">{plan.name}</h2>
                <p className="text-[12px] text-deepseek-textSecondary">{plan.description}</p>
              </div>
            </div>
            <button onClick={() => setDetailPlan(null)} aria-label={t('common.close')} className="btn-icon"><X size={20} /></button>
          </div>

          <div className="px-6 py-5">
            {/* Price + quota */}
            <div className="flex items-baseline gap-2 mb-1">
              <span className="text-[32px] font-bold text-deepseek-text">{formatPrice(plan.price)}</span>
              <span className="text-[14px] text-deepseek-textSecondary">/ {formatDays(plan.duration_days)}</span>
            </div>
            <div className="text-[13px] text-deepseek-textSecondary mb-5">{t('adminPages.upgrade.totalCredit', { amount: totalUSD.toFixed(2) })}</div>

            {/* Rounds table */}
            <div className={`rounded-xl p-4 mb-4 ${style.bg} border ${style.border}`}>
              <h4 className={`text-[13px] font-semibold ${style.color} mb-3`}>{t('adminPages.upgrade.estimates')}</h4>
              <table className="w-full text-[13px]">
                <thead>
                  <tr className="text-deepseek-textSecondary">
                    <th className="text-left pb-2 font-normal">{t('adminPages.upgrade.period')}</th>
                    <th className="text-right pb-2 font-normal">{t('adminPages.upgrade.long')}</th>
                    <th className="text-right pb-2 font-normal">{t('adminPages.upgrade.short')}</th>
                  </tr>
                </thead>
                <tbody className="text-deepseek-text">
                  {hasWindow && (
                    <tr className="border-t border-black/5">
                      <td className="py-2">{t('adminPages.upgrade.fiveHours')}</td>
                      <td className="text-right py-2 font-medium">{t('adminPages.upgrade.roundEstimate', { count: opusWindow })}</td>
                      <td className="text-right py-2 font-medium">{t('adminPages.upgrade.roundEstimate', { count: opusShortWindow })}</td>
                    </tr>
                  )}
                  {hasWeekly && (
                    <tr className="border-t border-black/5">
                      <td className="py-2">{t('adminPages.upgrade.weekly')}</td>
                      <td className="text-right py-2 font-medium">{t('adminPages.upgrade.roundEstimate', { count: opusWeekly })}</td>
                      <td className="text-right py-2 font-medium">{t('adminPages.upgrade.roundEstimate', { count: estimateRounds(plan.weekly_budget, opusShortCost) })}</td>
                    </tr>
                  )}
                  <tr className="border-t border-black/5">
                    <td className="py-2">{t('adminPages.upgrade.durationCredit', { duration: formatDays(plan.duration_days) })}</td>
                    <td className="text-right py-2 font-medium">{t('adminPages.upgrade.roundEstimate', { count: opusTotal })}</td>
                    <td className="text-right py-2 font-medium">{t('adminPages.upgrade.roundEstimate', { count: opusShortTotal })}</td>
                  </tr>
                </tbody>
              </table>
              <div className="mt-2 pt-2 border-t border-black/5 text-[11px] text-deepseek-textSecondary">
                {t('adminPages.upgrade.sonnetEstimate', { long: sonnetTotal, short: sonnetShortTotal })}
              </div>
            </div>

            {/* Estimation note */}
            <div className="bg-deepseek-hover rounded-xl p-4 mb-4 text-[12px] text-deepseek-textSecondary leading-relaxed">
              <p className="mb-1.5"><span className="font-medium text-deepseek-textSecondary">{t('adminPages.upgrade.long')}</span> {t('adminPages.upgrade.longHint')}</p>
              <p className="mb-1.5"><span className="font-medium text-deepseek-textSecondary">{t('adminPages.upgrade.short')}</span> {t('adminPages.upgrade.shortHint')}</p>
              <p>{t('adminPages.upgrade.estimateNote')}</p>
            </div>

            {/* Features */}
            <div className="mb-5">
              <h4 className="text-[13px] font-semibold text-deepseek-text mb-2">{t('adminPages.upgrade.features')}</h4>
              <div className="grid grid-cols-2 gap-x-4 gap-y-1.5 text-[12px] text-deepseek-textSecondary">
                {[
                  t('adminPages.upgrade.opus'),
                  t('adminPages.upgrade.sonnet'),
                  t('adminPages.upgrade.gpt'),
                  t('adminPages.upgrade.thinking'),
                  t('adminPages.upgrade.web'),
                  t('adminPages.upgrade.documents'),
                  t('adminPages.upgrade.python'),
                  t('adminPages.upgrade.images'),
                  t('adminPages.upgrade.files'),
                  t('adminPages.upgrade.charts'),
                ].map(f => (
                  <div key={f} className="flex items-center gap-1.5">
                    <Check size={12} className="text-success flex-shrink-0" />
                    <span>{f}</span>
                  </div>
                ))}
              </div>
            </div>

            {error && <div className="mb-3 p-2 bg-red-50 text-red-600 text-[13px] rounded-lg">{error}</div>}

            <button
              onClick={() => !disabled && handleBuy(plan)}
              disabled={disabled}
              className={`btn w-full ${disabled ? 'btn-secondary' : 'btn-primary'}`}
            >
              {isCurrent ? t('adminPages.upgrade.currentPlan') : blockedBySub ? t('adminPages.upgrade.blocked') : isUpgrade ? t('adminPages.upgrade.upgradePrice', { price: formatPrice(getUpgradePrice(plan)) }) : t('adminPages.upgrade.buy')}
            </button>
          </div>
        </div>
      </div>
    );
  };

  return (
    <div className="flex-1 flex flex-col h-full overflow-y-auto bg-deepseek-bg">
      <div className="max-w-[1000px] w-full mx-auto px-6 py-10">
        <div className="mb-8 text-center">
          <h1 className="page-title text-[26px] mb-2">{t('adminPages.upgrade.title')}</h1>
          <p className="text-[15px] text-deepseek-textSecondary">{t('adminPages.upgrade.subtitle')}</p>
        </div>

        {/* Plan Cards */}
        {payStep === 'select' && (
          <>
            {/* Feature banner */}
            <div className="mb-6 px-5 py-4 rounded-2xl bg-deepseek-hover border border-deepseek-border">
              <p className="text-[13px] text-deepseek-textSecondary text-center leading-relaxed mb-2">
                {t('adminPages.upgrade.overview')}
              </p>
              <p className="text-[12px] text-deepseek-textSecondary/70 text-center leading-relaxed">
                {t('adminPages.upgrade.usageHint')}
              </p>
            </div>

            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-5 mb-8">
              {plans.map(plan => {
                const style = PLAN_STYLES[plan.name] || DEFAULT_STYLE;
                const Icon = style.icon;
                const isCurrent = currentPlanPrice !== null && plan.price === currentPlanPrice;
                const hasWindow = plan.window_budget > 0;
                const hasWeekly = plan.weekly_budget > 0;
                const opusWeekly = hasWeekly ? estimateRounds(plan.weekly_budget, opusCost) : 0;
                const opusShortWeekly = hasWeekly ? estimateRounds(plan.weekly_budget, opusShortCost) : 0;
                return (
                  <div
                    key={plan.id}
                    onClick={() => setDetailPlan(plan)}
                    className={`relative flex flex-col p-5 rounded-2xl border-2 transition-all cursor-pointer hover:shadow-md bg-deepseek-input ${
                      isCurrent ? 'border-success bg-success-subtle' : `${style.border} hover:border-deepseek-textSecondary`
                    }`}
                  >
                    {isCurrent && (
                      <div className="absolute top-3 right-3 flex items-center gap-0.5 px-2 py-0.5 bg-success-subtle text-success text-[11px] font-medium rounded-full">
                        <Check size={11} /> {t('adminPages.upgrade.currentPlan')}
                      </div>
                    )}
                    {!isCurrent && style.badgeKey && (
                      <div className={`absolute top-3 right-3 px-2 py-0.5 ${style.bg} ${style.color} text-[11px] font-medium rounded-full`}>
                        {t(style.badgeKey)}
                      </div>
                    )}
                    <div className="flex items-center gap-3 mb-3">
                      <div className={`w-10 h-10 rounded-xl flex items-center justify-center ${style.bg} ${style.color}`}>
                        <Icon size={20} />
                      </div>
                      <div>
                        <h3 className="text-[16px] font-semibold text-deepseek-text">{plan.name}</h3>
                        <div className="text-[12px] text-deepseek-textSecondary">{formatDays(plan.duration_days)}</div>
                      </div>
                    </div>
                    <div className="text-[24px] font-bold text-deepseek-text mb-2">{formatPrice(plan.price)}</div>
                    <div className="text-[12px] text-deepseek-textSecondary space-y-1 mb-3">
                      {hasWindow && <div>{hasWeekly
                        ? t('adminPages.upgrade.windowAndWeek', { window: plan.window_budget.toFixed(2), weekly: plan.weekly_budget.toFixed(2) })
                        : t('adminPages.upgrade.windowOnly', { amount: plan.window_budget.toFixed(2) })}</div>}
                      {!hasWindow && hasWeekly && <div>{t('adminPages.upgrade.weeklyLimit', { amount: plan.weekly_budget.toFixed(2) })}</div>}
                      {hasWeekly ? (
                        <div>{t('adminPages.upgrade.weeklyEstimate', { short: opusShortWeekly, long: opusWeekly })}</div>
                      ) : (
                        <div>{t('adminPages.upgrade.totalCredit', { amount: (plan.token_quota / 10000).toFixed(2) })}</div>
                      )}
                    </div>
                    <div className={`mt-auto text-center py-2 rounded-lg text-[13px] font-medium ${style.bg} ${style.color}`}>
                      {t('adminPages.upgrade.details')}
                    </div>
                  </div>
                );
              })}
            </div>

            {/* Redemption Code */}
            <div className="max-w-[480px] mx-auto rounded-2xl border border-deepseek-border p-6">
              <h3 className="text-[15px] font-semibold text-deepseek-text mb-3">{t('adminPages.upgrade.redeemHeading')}</h3>
              <div className="flex gap-3 mb-2">
                <input
                  type="text" value={redeemInput}
                  onChange={e => { setRedeemInput(formatRedeemInput(e.target.value)); setRedeemError(''); setRedeemResult(null); }}
                  placeholder={t('adminPages.upgrade.codePlaceholder')}
                  className="field-control flex-1 font-mono tracking-wider"
                  maxLength={19}
                  onKeyDown={e => { if (e.key === 'Enter') handleRedeem(); }}
                />
                <button
                  onClick={handleRedeem}
                  disabled={redeeming || redeemInput.replace(/[^a-zA-Z0-9]/g, '').length !== 16}
                  className="btn btn-primary"
                >{redeeming ? t('adminPages.upgrade.redeeming') : t('adminPages.upgrade.redeem')}</button>
              </div>
              {redeemError && <div className="mt-2 p-2 bg-red-500/10 text-red-500 dark:text-red-400 text-[13px] rounded-lg">{redeemError}</div>}
              {redeemResult && (
                <div className="mt-2 p-2 bg-green-500/10 text-green-700 dark:text-green-400 text-[13px] rounded-lg">
                  {t('adminPages.upgrade.redeemed', { plan: redeemResult.plan_name })}
                </div>
              )}
            </div>
          </>
        )}

        {/* Detail Modal */}
        {payStep === 'select' && detailPlan && renderDetailModal(detailPlan)}

        {/* Paying */}
        {payStep === 'paying' && detailPlan && (() => {
          const displayPrice = ((currentPlanPrice !== null && getUpgradePrice(detailPlan) < detailPlan.price
            ? getUpgradePrice(detailPlan) : detailPlan.price) / 100).toFixed(2);
          return (
          <div className="max-w-[460px] mx-auto">
            <div className="bg-deepseek-input rounded-t-2xl border border-b-0 border-deepseek-border px-6 py-4 flex items-center justify-between">
              <div className="flex items-center gap-3">
                <div className="flex items-center gap-2">
                  <div className="w-[28px] h-[28px] bg-accent rounded-[6px] flex items-center justify-center text-white">
                    <svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" fill="currentColor" viewBox="0 0 16 16">
                      <path d="M2.541 0H13.5a2.55 2.55 0 0 1 2.54 2.563v8.297c-.006 0-.531-.046-2.978-.813-.412-.14-.916-.327-1.479-.536q-.456-.17-.957-.353a13 13 0 0 0 1.325-3.373H8.822V4.649h3.831v-.634h-3.83V2.121H7.26c-.274 0-.274.273-.274.273v1.621H3.11v.634h3.875v1.136h-3.2v.634H9.99c-.227.789-.532 1.53-.894 2.202-2.013-.67-4.161-1.212-5.51-.878-.864.214-1.42.597-1.746.998-1.499 1.84-.424 4.633 2.741 4.633 1.872 0 3.675-1.053 5.072-2.787 2.08 1.008 6.37 2.738 6.387 2.745v.105A2.55 2.55 0 0 1 13.5 16H2.541A2.55 2.55 0 0 1 0 13.437V2.563A2.55 2.55 0 0 1 2.541 0"/>
                      <path d="M2.309 9.27c-1.22 1.073-.49 3.034 1.978 3.034 1.434 0 2.868-.925 3.994-2.406-1.602-.789-2.959-1.353-4.425-1.207-.397.04-1.14.217-1.547.58Z"/>
                    </svg>
                  </div>
                  <span className="text-accent text-[16px] font-bold tracking-tight">{t('adminPages.upgrade.alipay')}</span>
                </div>
                <div className="w-px h-5 bg-deepseek-border mx-1" />
                <span className="text-[15px] text-deepseek-text">{t('adminPages.upgrade.checkout')}</span>
              </div>
            </div>
            <div className="bg-deepseek-hover border-x border-deepseek-border">
              <div className="bg-deepseek-input mx-4 mt-4 rounded-lg px-5 py-4">
                <div className="flex items-center justify-between mb-1">
                  <span className="text-[13px] text-deepseek-textSecondary">{t('adminPages.upgrade.item')}</span>
                  <span className="text-[14px] text-deepseek-text">{detailPlan.name}</span>
                </div>
                <div className="flex items-center justify-between">
                  <span className="text-[13px] text-deepseek-textSecondary">{t('adminPages.upgrade.paymentAmount')}</span>
                  <div className="flex items-baseline">
                    <span className="text-[24px] font-semibold text-deepseek-text">{t('adminPages.dashboard.yuan', { amount: displayPrice })}</span>
                  </div>
                </div>
              </div>
              <div className="bg-deepseek-input mx-4 mt-3 mb-4 rounded-lg px-5 py-5 flex flex-col items-center">
                <div className="text-[14px] text-deepseek-text mb-4">
                  {t('adminPages.upgrade.scan')}
                </div>
                {qrcodeUrl ? (
                  qrcodeError ? (
                    <div className="w-[206px] h-[206px] rounded-lg bg-danger-subtle border border-danger/30 flex flex-col items-center justify-center gap-3">
                      <div className="text-center px-4">
                        <div className="text-[13px] text-danger mb-2">{t('adminPages.upgrade.qrError')}</div>
                        <button onClick={() => { setQrcodeError(false); const u = qrcodeUrl; setQrcodeUrl(''); setTimeout(() => setQrcodeUrl(u), 100); }} className="btn btn-secondary btn-sm">{t('common.retry')}</button>
                      </div>
                    </div>
                  ) : (
                    <img src={qrcodeUrl} alt={t('adminPages.upgrade.qrAlt')} className="w-[206px] h-[206px] rounded-lg" onError={() => setQrcodeError(true)} />
                  )
                ) : (
                  <div className="w-[206px] h-[206px] rounded-lg bg-deepseek-hover flex items-center justify-center">
                    <div className="text-[13px] text-deepseek-textSecondary">{t('common.loading')}</div>
                  </div>
                )}
              </div>
            </div>
            <div className="bg-deepseek-input rounded-b-2xl border border-t-0 border-deepseek-border px-6 py-3 flex justify-between items-center">
              <button onClick={handleRetry} className="btn btn-secondary btn-sm">{t('adminPages.upgrade.back')}</button>
              {payUrl && <a href={payUrl} target="_blank" rel="noopener noreferrer" className="text-[13px] text-accent hover:underline">{t('adminPages.upgrade.openPayment')}</a>}
            </div>
          </div>
          );
        })()}

        {/* Success */}
        {payStep === 'success' && (
          <div className="max-w-[400px] mx-auto">
            <div className="rounded-2xl border border-deepseek-border p-8 text-center bg-transparent">
              <div className="w-16 h-16 mx-auto bg-success-subtle rounded-full flex items-center justify-center mb-4">
                <svg width="32" height="32" viewBox="0 0 24 24" fill="none" stroke="var(--success)" strokeWidth="2.5" strokeLinecap="round" strokeLinejoin="round">
                  <polyline points="20 6 9 17 4 12" />
                </svg>
              </div>
              <h3 className="text-[18px] font-semibold text-deepseek-text mb-2">{t('adminPages.upgrade.paid')}</h3>
              <p className="text-[14px] text-deepseek-textSecondary mb-6">{t('adminPages.upgrade.active')}</p>
              <button onClick={onClose} className="btn btn-primary w-full">{t('adminPages.upgrade.start')}</button>
            </div>
          </div>
        )}

        {/* Timeout */}
        {payStep === 'timeout' && (
          <div className="max-w-[400px] mx-auto">
            <div className="rounded-2xl border border-deepseek-border p-8 text-center bg-transparent">
              <h3 className="text-[16px] font-semibold text-deepseek-text mb-2">{t('adminPages.upgrade.expired')}</h3>
              <p className="text-[14px] text-deepseek-textSecondary mb-6">{t('adminPages.upgrade.timeoutHint')}</p>
              <button onClick={handleRetry} className="btn btn-primary w-full">{t('adminPages.upgrade.retryPayment')}</button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
};

export default UpgradePlan;
