import { useState } from 'react';
import { CircleStop, Database, GitBranch, Loader2, ThumbsDown, ThumbsUp } from 'lucide-react';
import CopyButton from '../trajectory/CopyButton';
import { extractTextContent, formatMessageTime } from '../../utils/messageHelpers';
import { feedbackKey, useMessageFeedbackStore } from './feedback';
import { aggregateUsage, formatTokens } from '../usage/model';
import UsagePopover from '../usage/UsagePopover';
import TokenUsageDetails from '../usage/TokenUsageDetails';
import { useI18n } from '../../hooks/useI18n';

export default function ResponseFooter({ message, index, conversationId, disabled = false, readOnly = false, onBranch }: {
  message: any;
  index: number;
  conversationId?: string | null;
  disabled?: boolean;
  readOnly?: boolean;
  onBranch?: (index: number) => void | Promise<void>;
}) {
  const { t } = useI18n();
  const key = feedbackKey(conversationId || 'unsaved', index, message);
  const rating = useMessageFeedbackStore(state => state.ratings[key]);
  const toggle = useMessageFeedbackStore(state => state.toggle);
  const [branching, setBranching] = useState(false);
  const [error, setError] = useState('');
  const usage = aggregateUsage([message], 'message');
  const time = message.created_at || (message.processEndedAt ? new Date(message.processEndedAt).toISOString() : null);
  const buttonClass = 'inline-flex items-center justify-center rounded-lg p-2 text-deepseek-textSecondary hover:bg-deepseek-hover hover:text-deepseek-text focus-visible:ring-2 focus-visible:ring-blue-400 disabled:opacity-40 disabled:cursor-not-allowed';

  return <div className="mt-4 mb-2" aria-label={t('responseFooter.actions')}>
    <div className="flex flex-wrap items-center gap-1 text-[13px] text-deepseek-textSecondary">
      <CopyButton text={extractTextContent(message.content)} label={t('responseFooter.copy')} />
      {!readOnly && <><button type="button" aria-label={t('responseFooter.good')} title={t('responseFooter.good')} aria-pressed={rating === 'up'}
        className={`${buttonClass} ${rating === 'up' ? 'bg-deepseek-hover text-deepseek-text' : ''}`} onClick={() => toggle(key, 'up')}>
        <ThumbsUp size={17} fill={rating === 'up' ? 'currentColor' : 'none'} />
      </button>
      <button type="button" aria-label={t('responseFooter.bad')} title={t('responseFooter.bad')} aria-pressed={rating === 'down'}
        className={`${buttonClass} ${rating === 'down' ? 'bg-deepseek-hover text-deepseek-text' : ''}`} onClick={() => toggle(key, 'down')}>
        <ThumbsDown size={17} fill={rating === 'down' ? 'currentColor' : 'none'} />
      </button>
      <button type="button" aria-label={t('responseFooter.branch')} title={t('responseFooter.branch')}
        disabled={disabled || branching} className={buttonClass} onClick={async () => {
          setError(''); setBranching(true);
          try { await onBranch?.(index); }
          catch (err) { setError(err instanceof Error ? err.message : t('responseFooter.branchFailed')); }
          finally { setBranching(false); }
        }}>
        {branching ? <Loader2 size={17} className="animate-spin" /> : <GitBranch size={17} />}
      </button>
      </>}
      {/* Replies copied into a branch made no requests here; their usage stays with the source. */}
      {!(usage.total === 0 && usage.measuredRequests === 0) && <UsagePopover label={t('chatChrome.turnUsage')} trigger={<><Database size={17} /><span>{t('chatChrome.usage')} {usage.total != null ? `${formatTokens(usage.total)} tok` : t('chatChrome.unavailable')}</span></>}>
        <TokenUsageDetails usage={usage} showModels />
      </UsagePopover>}
      {message.turn?.status === 'cancelled' && <span className="ml-2 inline-flex items-center gap-1 rounded-md bg-deepseek-hover px-1.5 py-0.5 text-[12px]" title={t('responseFooter.stoppedTitle')}><CircleStop size={13} aria-hidden="true" />{t('responseFooter.stopped')}</span>}
      {time && <time className="ml-2" dateTime={time} title={new Date(time).toLocaleString()}>{formatMessageTime(time)}</time>}
    </div>
    {error && <p role="alert" className="mt-1 text-[12px] text-red-500">{error}</p>}
  </div>;
}
