import { useEffect, useId, useRef, useState } from 'react';
import MarkdownRenderer from '../../components/MarkdownRenderer';
import { copyToClipboard } from '../../utils/clipboard';
import './PlanApprovalDialog.css';
import { useI18n } from '../../hooks/useI18n';

export interface PlanApprovalRequest {
  type: 'plan_approval';
  version: 1;
  sessionId: string;
  requestId: string;
  toolUseId: string;
  planVersion: string;
  plan: string;
  planFilePath: string;
  status: string;
  choices: Array<{ mode: 'ask' | 'auto' | 'bypass'; context: 'keep' | 'clear'; enabled: boolean; disabledReason?: string }>;
}

export interface PlanApprovalResponse {
  type: 'plan_approval_response';
  version: 1;
  sessionId: string;
  requestId: string;
  toolUseId: string;
  planVersion: string;
  action: 'approve' | 'revise';
  mode?: 'ask' | 'auto' | 'bypass';
  context?: 'keep' | 'clear';
  feedback?: string;
}

interface Props {
  request: PlanApprovalRequest;
  active?: boolean;
  onSubmit: (response: PlanApprovalResponse) => Promise<void>;
  onClose: () => void;
  onOpen: (path: string) => void | Promise<void>;
}

export default function PlanApprovalDialog({ request, active = true, onSubmit, onClose, onOpen }: Props) {
  const { t } = useI18n();
  const titleId = useId();
  const descriptionId = useId();
  const panel = useRef<HTMLDivElement>(null);
  const [choice, setChoice] = useState('ask:keep');
  const [revising, setRevising] = useState(false);
  const [feedback, setFeedback] = useState('');
  const [pending, setPending] = useState(false);
  const submitting = useRef(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const selected = request.choices.find(item => `${item.mode}:${item.context}` === choice);
  const inactive = request.status !== 'pending';

  useEffect(() => {
    if (!active) return;
    const previous = document.activeElement as HTMLElement | null;
    panel.current?.focus();
    return () => { if (previous?.isConnected) previous.focus(); };
  }, [active]);

  async function submit() {
    if (submitting.current || inactive || (!revising && !selected?.enabled) || (revising && !feedback.trim())) return;
    submitting.current = true;
    setPending(true);
    setError('');
    try {
      await onSubmit({
        type: 'plan_approval_response', version: 1,
        sessionId: request.sessionId, requestId: request.requestId,
        toolUseId: request.toolUseId, planVersion: request.planVersion,
        action: revising ? 'revise' : 'approve',
        ...(revising ? { feedback: feedback.trim() } : { mode: selected!.mode, context: selected!.context }),
      });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : t('planReview.submitFailed'));
    } finally {
      submitting.current = false;
      setPending(false);
    }
  }

  async function copy(text: string) {
    if (await copyToClipboard(text)) setNotice(t('planReview.copied'));
    else setError(t('planReview.copyFailed'));
  }

  return <div className="plan-review-backdrop">
    <div ref={panel} className="plan-review" role="dialog" aria-modal="true" aria-labelledby={titleId}
      aria-describedby={descriptionId} tabIndex={-1} onKeyDown={event => {
        event.stopPropagation();
        if (event.key === 'Escape') { event.preventDefault(); if (!pending) onClose(); }
        if (event.key === 'Tab') {
          const focusable = Array.from(panel.current?.querySelectorAll<HTMLElement>('button:not(:disabled), input:not(:disabled), textarea:not(:disabled), a[href], summary') || []);
          const first = focusable[0];
          const last = focusable[focusable.length - 1];
          if (event.shiftKey && (document.activeElement === first || document.activeElement === panel.current)) {
            event.preventDefault(); last?.focus();
          } else if (!event.shiftKey && (document.activeElement === last || document.activeElement === panel.current)) {
            event.preventDefault(); first?.focus();
          }
        }
      }}>
      <header className="plan-review-header">
        <div><h2 id={titleId}>{t('planReview.title')}</h2><p id={descriptionId}>{t('planReview.description')}</p></div>
        <button type="button" aria-label={t('planReview.collapse')} disabled={pending} onClick={onClose}>×</button>
      </header>
      <section className="plan-review-body" aria-label={t('planReview.planBody')}>
        <div className="plan-review-toolbar">
          <strong>{t('planReview.plan')}</strong>
          <button type="button" onClick={() => void copy(request.plan)}>{t('planReview.copyPlan')}</button>
          <button type="button" disabled={!request.planFilePath} onClick={() => {
            void Promise.resolve().then(() => onOpen(request.planFilePath)).catch(cause => setError(String(cause)));
          }}>{t('planReview.open')}</button>
        </div>
        {request.planFilePath && <details className="plan-review-path"><summary>{t('planReview.planPath')}</summary>
          <code>{request.planFilePath}</code><button type="button" onClick={() => void copy(request.planFilePath)}>{t('planReview.copyPath')}</button>
        </details>}
        <MarkdownRenderer content={request.plan} />
      </section>
      <footer className="plan-review-footer">
        <fieldset disabled={pending || inactive}><legend>{t('planReview.howToRun')}</legend>
          <div className="plan-review-choices">{request.choices.map(item => {
            const value = `${item.mode}:${item.context}`;
            return <label key={value} title={item.disabledReason}>
              <input type="radio" name={titleId} value={value} checked={choice === value} disabled={!item.enabled}
                onChange={() => setChoice(value)} />
              <span>{t('planReview.choice', { context: t(item.context === 'keep' ? 'planReview.keepContext' : 'planReview.clearContext'), mode: t(item.mode === 'ask' ? 'planReview.modeAsk' : item.mode === 'auto' ? 'planReview.modeAuto' : 'planReview.modeBypass') })}
                {!item.enabled && <small>{item.disabledReason || t('planReview.notAllowed')}</small>}</span>
            </label>;
          })}</div>
        </fieldset>
        {selected?.context === 'clear' && <p className="plan-review-help">{t('planReview.clearHelp')}</p>}
        {revising && <label className="plan-review-feedback">{t('planReview.feedback')}<textarea autoFocus rows={3} value={feedback}
          disabled={pending || inactive} onChange={event => setFeedback(event.target.value)} /></label>}
        {inactive && <p role="status">{t('planReview.inactive')}</p>}
        {error && <p role="alert">{error}</p>}
        <span role="status" className="plan-review-help">{notice}</span>
        <div className="plan-review-actions">
          <button type="button" disabled={pending || inactive} onClick={() => setRevising(!revising)}>{t(revising ? 'planReview.backToApproval' : 'planReview.requestChanges')}</button>
          <button type="button" className="plan-review-primary" disabled={pending || inactive || (revising ? !feedback.trim() : !selected?.enabled)} onClick={() => void submit()}>
            {t(pending ? 'planReview.submitting' : revising ? 'planReview.submitFeedback' : 'planReview.approve')}
          </button>
        </div>
      </footer>
    </div>
  </div>;
}
