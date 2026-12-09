import { useState } from 'react';
import { useI18n } from '../hooks/useI18n';

export interface ToolPermissionRequest {
  request_id: string;
  tool_use_id: string;
  tool_name: string;
  session_id?: string;
  input?: any;
  allow_session?: boolean;
  toolscript?: { parent_tool_use_id: string; task_id: string };
}
const httpChoices = [
  ['http_once', 'toolPermission.httpOnce'],
  ['http_session', 'toolPermission.httpSession'],
  ['http_project', 'toolPermission.httpProject'],
  ['http_user', 'toolPermission.httpUser'],
] as const;
export type ToolPermissionChoice = 'allow' | 'deny' | 'allow_session' | typeof httpChoices[number][0];

export default function ToolPermissionPrompt({ request, workspace, onRespond, onCancel }: {
  request: ToolPermissionRequest;
  workspace?: string;
  onRespond: (choice: ToolPermissionChoice) => Promise<void>;
  onCancel?: () => Promise<void>;
}) {
  const { t } = useI18n();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const respond = async (choice: ToolPermissionChoice | 'cancel') => {
    setPending(true);
    setError('');
    try {
      if (choice === 'cancel') await onCancel?.();
      else await onRespond(choice);
    }
    catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)); }
    finally { setPending(false); }
  };
  const http = request.tool_name === 'WebFetchHttp';
  const shell = request.tool_name === 'Bash';
  const python = request.tool_name === 'Python';
  const env = python && request.input?.env && typeof request.input.env === 'object'
    ? Object.entries(request.input.env as Record<string, string>)
    : [];
  const saveTarget = python && request.input?.save_name
    ? (() => {
        const separator = workspace?.includes('\\') ? '\\' : '/';
        const base = workspace ? `${workspace.replace(/[\\/]+$/, '')}${separator}temp` : '<workspace>/temp';
        return `${base}${separator}${request.input.save_name.replace(/[\\/]/g, separator)}`;
      })()
    : '';
  return <div className="fixed inset-0 z-[200] flex items-center justify-center bg-[var(--bg-overlay)] p-4">
    <div role="dialog" aria-modal="true" aria-label={t('toolPermission.dialog')} className="w-[640px] max-w-full max-h-[80vh] overflow-auto rounded-xl border border-deepseek-border bg-deepseek-input p-5 shadow-elev-xl">
      <h3 className="mb-2 text-[15px] font-semibold text-deepseek-text">{shell ? t('toolPermission.bash') : python ? t('toolPermission.python') : http ? t('toolPermission.http') : request.tool_name}</h3>
      {request.toolscript && <p className="mb-2 text-sm text-deepseek-textSecondary">{t('toolPermission.fromToolScript', { parent: request.toolscript.parent_tool_use_id })}</p>}
      {(shell || python) && request.input?.description && <p className="mb-2 text-sm text-deepseek-textSecondary">{request.input.description}</p>}
      {http && <div className="mb-3 space-y-2 break-words text-sm text-deepseek-text">
        <p>{t('toolPermission.httpRisk')}</p>
        <p>{t('toolPermission.origin')} <strong>{request.input?.origin}</strong></p>
        <p>{t('toolPermission.requestedUrl')} {request.input?.url}</p>
        {request.input?.local === true && <p>{t('toolPermission.localRisk')}</p>}
        {typeof request.input?.reason === 'string' && request.input.reason && <p>{t('toolPermission.httpsFailed')} {request.input.reason}</p>}
      </div>}
      {!http && <pre className="mb-3 max-h-[40vh] overflow-auto whitespace-pre-wrap break-words rounded-lg border border-deepseek-border bg-deepseek-input p-3 text-xs text-deepseek-text">{python ? request.input?.code : shell ? request.input?.command : JSON.stringify(request.input, null, 2)}</pre>}
      {python && (env.length > 0 || request.input?.cwd || request.input?.interpreter || request.input?.conda || request.input?.save_name) && <dl className="mb-3 space-y-1 text-xs text-deepseek-textSecondary" aria-label={t('toolPermission.pythonDetails')}>
        {request.input?.interpreter && <div><dt className="inline font-semibold">{t('toolPermission.interpreter')} </dt><dd className="inline font-mono">{request.input.interpreter}</dd></div>}
        {request.input?.conda && <div><dt className="inline font-semibold">{t('toolPermission.conda')} </dt><dd className="inline font-mono">{request.input.conda}</dd></div>}
        {request.input?.cwd && <div><dt className="inline font-semibold">{t('toolPermission.cwd')} </dt><dd className="inline font-mono">{request.input.cwd}</dd></div>}
        {request.input?.save_name && <div><dt className="inline font-semibold">{t('toolPermission.willWrite')} </dt><dd className="inline font-mono">{saveTarget}</dd></div>}
        {env.length > 0 && <div><dt className="font-semibold">{t('toolPermission.environment')}</dt><dd><ul className="font-mono">{env.map(([key, value]) => <li key={key}>{key}={String(value)}</li>)}</ul></dd></div>}
      </dl>}
      {error && <p role="alert" className="mb-3 text-sm text-red-500">{error}</p>}
      <div className="flex flex-wrap justify-end gap-2">
        {onCancel && <button disabled={pending} onClick={() => void respond('cancel')} className="btn btn-ghost mr-auto">{t('toolPermission.cancelTurn')}</button>}
        <button disabled={pending} onClick={() => void respond('deny')} className="btn btn-secondary">{t('toolPermission.deny')}</button>
        {shell && request.allow_session === true && <button disabled={pending} onClick={() => void respond('allow_session')} className="btn btn-secondary">{t('toolPermission.allowSession')}</button>}
        {http ? httpChoices.map(([choice, label]) => <button key={choice} disabled={pending} onClick={() => void respond(choice)} className="btn btn-secondary">{t(label)}</button>) : <button disabled={pending} onClick={() => void respond('allow')} className="btn btn-primary">{t('toolPermission.allow')}</button>}
      </div>
    </div>
  </div>;
}
