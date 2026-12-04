import { Loader2 } from 'lucide-react';
import { useI18n } from '../hooks/useI18n';
import type { OcrProgressState } from '../stores/useChatStore';

const BACKEND_LABELS: Record<string, string> = {
  cpu: 'CPU',
  directml: 'DirectML',
  cuda: 'CUDA',
  openvino: 'OpenVINO',
  'openvino-npu': 'OpenVINO NPU',
  'openvino-gpu': 'OpenVINO GPU',
  qnn: 'QNN',
};

/** The execution provider badge, or an empty string when unknown. */
export function ocrBackendLabel(backend: string | null): string {
  if (!backend) return '';
  return BACKEND_LABELS[backend] ?? backend.toUpperCase();
}

/**
 * Compact live status for local OCR. The parent renders it only for the active
 * conversation; a terminal frame or a stream end clears the store so it never
 * becomes a stale progress bar.
 */
export default function OcrProgressBanner({ progress }: { progress: OcrProgressState | null }) {
  const { t } = useI18n();
  if (!progress || progress.done) return null;
  const stageKey = `ocr.stage.${progress.stage}`;
  const translated = t(stageKey);
  const stage = translated === stageKey ? progress.stage : translated;
  const backend = ocrBackendLabel(progress.backend);
  const percent = progress.total > 0
    ? Math.min(100, Math.max(0, Math.round((progress.current / progress.total) * 100)))
    : 0;
  return (
    <div
      role="status"
      aria-live="polite"
      data-testid="ocr-progress-banner"
      className="w-[min(420px,92vw)] px-3 py-2 bg-deepseek-input border border-deepseek-border rounded-lg shadow-lg text-[13px] text-deepseek-text"
    >
      <div className="flex items-center gap-2 min-w-0">
        <Loader2 size={14} className="shrink-0 animate-spin text-deepseek-textSecondary" />
        <span className="font-medium shrink-0">{t('ocr.running')}</span>
        <span className="truncate text-deepseek-textSecondary">{stage}</span>
        {progress.total > 0 && (
          <span className="ml-auto shrink-0 tabular-nums text-deepseek-textSecondary">
            {progress.current}/{progress.total}
          </span>
        )}
        {backend && (
          <span
            data-testid="ocr-backend"
            className="shrink-0 px-1.5 py-0.5 rounded bg-deepseek-hover text-[11px] font-medium text-deepseek-textSecondary"
          >
            {backend}
          </span>
        )}
      </div>
      {progress.total > 0 && (
        <div className="mt-1.5 h-1 rounded-full bg-deepseek-border overflow-hidden">
          <div
            role="progressbar"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={percent}
            className="h-full bg-deepseek-accent transition-[width] duration-200"
            style={{ width: `${percent}%` }}
          />
        </div>
      )}
      {progress.message && (
        <div className="mt-1 truncate text-[12px] text-deepseek-textSecondary">{progress.message}</div>
      )}
    </div>
  );
}
