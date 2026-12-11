import LearningPanel from './LearningPanel';
import ProjectRemotePanel from './ProjectRemotePanel';
import ScheduledPromptsPanel from './ScheduledPromptsPanel';
import SkillImportPanel from './SkillImportPanel';
import React, { useCallback, useEffect, useState } from 'react';
import { invokeDesktop as invoke } from '../platform/native';
import { hasNativeDesktop } from '../services/bridgeConnection';
import MagicDocsPanel from './MagicDocsPanel';
import LegacySessionImport from './LegacySessionImport';
import TeamContextSharing from './TeamContextSharing';
import McpHosts from './McpHosts';
import InstalledPlugins from './InstalledPlugins';
import PeripheralDiagnostics from './PeripheralDiagnostics';
import { startVisiblePolling } from '../hooks/useVisiblePolling';
import { useI18n } from '../hooks/useI18n';
import { SettingsSection } from './ui/SettingsSection';

interface Memory { id: string; title: string; content: string; tags: string[]; revision: number; deleted: boolean }
interface Snapshot {
  voice: {endpoint: string; model: string; credential: string; language: string | null} | null;
  team: {endpoint: string; team: string; credential: string} | null;
  services: {name: string; pid: number; state: string; error: string | null; completed: number}[];
  memories: Memory[]; conflicts: {local: Memory; remote: Memory}[];
}
const button = 'btn btn-secondary';
const command = (request: Record<string, unknown>) => invoke('peripheral_command', {request});
// Keep the active credential intact when endpoint validation or authentication fails.
async function configure(action: string, config: Record<string, unknown>, value: string) {
  // The web server reads service credentials from its own environment.
  const staged = value && hasNativeDesktop();
  const name = staged ? `STAGED_${crypto.randomUUID().replaceAll('-', '_')}` : config.credential as string;
  if (staged) await invoke('peripheral_credential', {name, value});
  try {return await command({action, config: {...config, credential: name}});}
  catch (failure) {
    if (staged) await invoke('peripheral_credential_delete', {name}).catch(() => {});
    throw failure;
  }
}

/** One tool in a settings group, opened in place below its description. */
function ToolRow({ label, description, children }: { label: string; description: string; children: React.ReactNode }) {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  return <div className="px-4 py-3.5">
    <div className="flex items-center justify-between gap-6">
      <div className="min-w-0">
        <div className="text-[13px] font-medium text-deepseek-text">{label}</div>
        <p className="mt-0.5 text-[12px] leading-[18px] text-deepseek-textSecondary">{description}</p>
      </div>
      <button className={`${button} shrink-0`} aria-expanded={open} onClick={() => setOpen(!open)}>{open ? t('services.hide') : t('services.open')}</button>
    </div>
    {open && <div className="mt-3">{children}</div>}
  </div>;
}

export default function ServicesSettings() {
  const { t } = useI18n();
  const desktop = hasNativeDesktop();
  const [showTeamContext,setShowTeamContext]=useState(false);
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [error, setError] = useState(''); const [message, setMessage] = useState(''); const [busy, setBusy] = useState(false);
  const [voiceUrl, setVoiceUrl] = useState(''); const [voiceModel, setVoiceModel] = useState('whisper-1'); const [voiceKey, setVoiceKey] = useState('');
  const [teamUrl, setTeamUrl] = useState(''); const [teamId, setTeamId] = useState(''); const [teamKey, setTeamKey] = useState('');
  const [editing, setEditing] = useState<string | null>(null);
  const [title, setTitle] = useState(''); const [content, setContent] = useState(''); const [tags, setTags] = useState('');
  const [legacySource, setLegacySource] = useState(''); const [importReport, setImportReport] = useState<{imported: number; skipped: number; backup: string | null; preview: boolean} | null>(null);
  const refresh = useCallback(async () => {
    const data = await invoke<Snapshot>('peripheral_command', {request: {action: 'status'}});
    setSnapshot(data); return data;
  }, []);
  useEffect(() => {
    refresh().then(data => {
      if (data.voice) {setVoiceUrl(data.voice.endpoint); setVoiceModel(data.voice.model);}
      if (data.team) {setTeamUrl(data.team.endpoint); setTeamId(data.team.team);}
    }).catch(failure => setError(String(failure)));
    return startVisiblePolling(() => refresh().catch(failure => setError(String(failure))), 3000, { immediate: false });
  }, [refresh]);
  const run = async (operation: () => Promise<unknown>, success: string) => {
    setBusy(true); setError(''); setMessage('');
    try {await operation(); await refresh(); setMessage(success);} catch (failure) {setError(String(failure));} finally {setBusy(false);}
  };
  const resetEditor = () => {setEditing(null); setTitle(''); setContent(''); setTags('');};
  const field = (label: string, value: string, setter: (s: string) => void, password = false) => <label className="grid gap-1 text-[13px] text-deepseek-textSecondary">{label}<input type={password ? 'password' : 'text'} className="field-control" value={value} onChange={e => setter(e.target.value)} /></label>;
  // On the web, a credential field would be ignored: say where the server reads it instead.
  const credential = (label: string, value: string, setter: (s: string) => void, variable: string) => desktop
    ? field(label, value, setter, true)
    : <p className="text-[12px] text-deepseek-textSecondary">{t('services.serverCredential', { name: variable })}</p>;
  const voiceCredential = snapshot?.voice?.credential || 'VOICE_API_KEY';
  const teamCredential = snapshot?.team?.credential || 'TEAM_SYNC_TOKEN';
  const card = 'space-y-3 px-4 py-4';
  return <div className="text-deepseek-text">
    <p className="mb-6 text-[13px] text-deepseek-textSecondary">{desktop ? t('services.description') : t('services.webDescription')}</p>
    {error && <p role="alert" className="mb-4 whitespace-pre-wrap text-[13px] text-red-500">{error}</p>}
    {message && <p role="status" className="mb-4 text-[13px]">{message}</p>}

    <SettingsSection title={t('services.documentsGroup')}>
      <ToolRow label={t('services.magicDocs.title')} description={t('services.magicDocs.summary')}><MagicDocsPanel /></ToolRow>
      <ToolRow label={t('services.learning.title')} description={t('services.learning.summary')}><LearningPanel /></ToolRow>
    </SettingsSection>

    <SettingsSection title={t('services.projectsGroup')}>
      <ToolRow label={t('services.project.title')} description={t('services.project.summary')}><ProjectRemotePanel /></ToolRow>
      <ToolRow label={t('services.schedules.title')} description={t('services.schedules.summary')}><ScheduledPromptsPanel /></ToolRow>
      <ToolRow label={t('services.skillImport.title')} description={t('services.skillImport.summary')}><SkillImportPanel /></ToolRow>
      <ToolRow label={t('services.sessionImport.title')} description={t('services.sessionImport.summary')}><LegacySessionImport /></ToolRow>
    </SettingsSection>

    <SettingsSection title={t('services.extensionsGroup')}>
      <ToolRow label={t('services.pluginsTitle')} description={t('services.pluginsSummary')}><InstalledPlugins /></ToolRow>
      <ToolRow label={t('services.mcpHosts.title')} description={t('services.mcpHosts.summary')}><McpHosts /></ToolRow>
      <ToolRow label={t('services.diagnostics.title')} description={t('services.diagnostics.summary')}><PeripheralDiagnostics /></ToolRow>
    </SettingsSection>

    <SettingsSection title={t('services.voice.title')} description={desktop ? t('services.voice.description') : undefined}>
      <div className={card}>
        {field(t('services.voice.endpoint'), voiceUrl, setVoiceUrl)}{field(t('services.voice.model'), voiceModel, setVoiceModel)}
        {credential(t('services.voice.credential'), voiceKey, setVoiceKey, voiceCredential)}
        <button disabled={busy || !voiceUrl || !voiceModel} className="btn btn-primary" onClick={() => run(async () => {
          await configure('voice_config', {endpoint: voiceUrl, model: voiceModel, credential: voiceCredential, language: snapshot?.voice?.language || null}, voiceKey);
          setVoiceKey('');
        }, t('services.voice.saved'))}>{t('services.voice.save')}</button>
      </div>
    </SettingsSection>

    <SettingsSection title={t('services.team.title')} description={t('services.team.description')}>
      <div className={card}>
        {field(t('services.team.endpoint'), teamUrl, setTeamUrl)}{field(t('services.team.id'), teamId, setTeamId)}
        {credential(t('services.team.credential'), teamKey, setTeamKey, teamCredential)}
        <div className="flex flex-wrap gap-2">
          <button className="btn btn-primary" disabled={busy || !teamUrl || !teamId} onClick={() => run(async () => {
            await configure('team_auth', {endpoint: teamUrl, team: teamId, credential: teamCredential}, teamKey);
            setTeamKey('');
          }, t('services.team.authenticated'))}>{t('services.team.authenticate')}</button>
          <button className={button} disabled={busy || !snapshot?.team} onClick={() => run(() => command({action: 'team_sync'}), t('services.team.synced'))}>{t('services.team.syncNow')}</button>
        </div>
      </div>
      {snapshot?.team && <>
        <div className={card}>
          <button className={button} aria-expanded={showTeamContext} onClick={()=>setShowTeamContext(!showTeamContext)}>{t('services.team.contextToggle')}</button>
          {showTeamContext&&<TeamContextSharing />}
        </div>
        <div className={card}>
          {field(t('services.team.legacySource'), legacySource, setLegacySource)}
          <div className="flex flex-wrap gap-2">
            <button disabled={busy || !legacySource} className={button} onClick={() => run(async () => {setImportReport(await command({action:'team_import', source:legacySource, preview:true}) as typeof importReport);}, t('services.team.previewDone'))}>{t('services.team.previewImport')}</button>
            <button disabled={busy || !legacySource} className={button} onClick={() => run(async () => {setImportReport(await command({action:'team_import', source:legacySource, preview:false}) as typeof importReport);}, t('services.team.importDone'))}>{t('services.team.backupImport')}</button>
          </div>
          {importReport && <p className="text-[13px]">
            {t(importReport.preview ? 'services.team.importPreviewReport' : 'services.team.importReport', { imported: importReport.imported, skipped: importReport.skipped })}
            {importReport.backup && ` ${t('services.team.importBackup', { path: importReport.backup })}`}
          </p>}
        </div>
        <div className={card}><h4 className="text-[13px] font-medium">{editing ? t('services.team.editMemory') : t('services.team.createMemory')}</h4>
          {field(t('services.team.memoryTitle'), title, setTitle)}
          <label className="grid gap-1 text-[13px] text-deepseek-textSecondary">{t('services.team.memoryContent')}<textarea className="field-control" value={content} onChange={e => setContent(e.target.value)} /></label>
          {field(t('services.team.memoryTags'), tags, setTags)}
          <div className="flex flex-wrap gap-2">
            <button className="btn btn-primary" disabled={busy || !content.trim()} onClick={() => run(async () => {
              await command({action: 'team_put', id: editing, title, content, tags: tags.split(',').map(tag => tag.trim()).filter(Boolean)});resetEditor();
            }, t('services.team.memorySaved'))}>{t('services.team.saveMemory')}</button>
            {editing && <button className={button} onClick={resetEditor}>{t('services.team.cancelEdit')}</button>}
          </div>
        </div>
        {snapshot.memories.map(memory => <article key={memory.id} className={card}><h4 className="text-[13px] font-medium">{memory.title}</h4><p className="whitespace-pre-wrap text-[13px]">{memory.content}</p>
          <small className="text-deepseek-textSecondary">{t('services.team.revision', { revision: memory.revision })}{memory.tags.length > 0 && ` · ${memory.tags.join(', ')}`}</small>
          <div className="flex flex-wrap gap-2">
            <button className={button} disabled={busy} onClick={() => {setEditing(memory.id);setTitle(memory.title);setContent(memory.content);setTags(memory.tags.join(','));}}>{t('services.team.edit')}</button>
            <button className={button} disabled={busy} onClick={() => {if (window.confirm(t('services.team.deleteConfirm', { title: memory.title }))) void run(() => command({action:'team_delete',id:memory.id}), t('services.team.deleted'));}}>{t('services.team.delete')}</button>
          </div></article>)}
        {snapshot.conflicts.map(conflict => <article key={conflict.local.id} className={`${card} border-l-2 border-orange-400`}><h4 className="text-[13px] font-medium">{t('services.team.conflict', { title: conflict.local.title })}</h4>
          <div className="grid gap-4 md:grid-cols-2">
            <div className="text-[13px]">{t('services.team.local')}{conflict.local.deleted && ` · ${t('services.team.deletedMark')}`}<p className="whitespace-pre-wrap">{conflict.local.content}</p></div>
            <div className="text-[13px]">{t('services.team.remote', { revision: conflict.remote.revision })}{conflict.remote.deleted && ` · ${t('services.team.deletedMark')}`}<p className="whitespace-pre-wrap">{conflict.remote.content}</p></div>
          </div>
          <div className="flex flex-wrap gap-2">{[true,false].map(keep => <button key={String(keep)} className={button} disabled={busy} onClick={() => run(() => command({action:'team_resolve',id:conflict.local.id,keep_local:keep}), t('services.team.resolved'))}>{keep ? t('services.team.keepLocal') : t('services.team.useRemote')}</button>)}</div>
        </article>)}
      </>}
    </SettingsSection>

    <SettingsSection title={t('services.sync.title')} description={desktop ? t('services.sync.description') : t('services.sync.webDescription')}>
      <div className={card}>
        <div className="flex flex-wrap gap-2">
          <button disabled={busy || !snapshot?.team} className={button} onClick={() => run(() => command({action:'start',interval:60}), t('services.sync.started'))}>{t('services.sync.start')}</button>
          <button disabled={busy} className={button} onClick={() => run(() => command({action:'stop'}), t('services.sync.stopped'))}>{t('services.sync.stop')}</button>
        </div>
        {snapshot?.services.map(service => <p key={service.name} className="text-[13px]">{t('services.sync.service', { name: service.name, state: service.state, pid: service.pid, completed: service.completed })}{service.error && <span className="text-red-500"> · {service.error}</span>}</p>)}
      </div>
    </SettingsSection>
  </div>;
}
