import React, { useState, useEffect, useCallback, useRef } from 'react';
import {
  X, Send, Link2, Unlink, Settings, CheckCircle2, XCircle, Loader2,
  QrCode, KeyRound, Users, MessageSquare, Shield, AlertTriangle,
  ChevronDown, BarChart3, FileText, Copy, Check, RefreshCw, Eye, EyeOff,
  UserCheck, UserX, Unlock
} from 'lucide-react';
import { useI18n } from '../hooks/useI18n';
import { copyToClipboard as copyText } from '../utils/clipboard';
import {
  imAPI, bridgeAPI, ImConnectionInfo, ImPlatformConfig, ImConnectionStatus,
  ImMessageStats, ImPermissionMode, ImPairingRequest, ImErrorLog,
} from '../utils/tauriAPI';
import type { BridgeInstanceInfo, FeishuCredentials } from '../utils/tauriAPI';
import { PlatformIcon } from './BrandIcons';
import { detectBridgePort } from '../api';
import {
  startImChannelLogin,
  getImChannelLoginStatus,
  cancelImChannelLogin,
  disconnectImChannel,
  type ImAuthState,
} from '../api/im';

interface IMIntegrationPanelProps {
  onClose: () => void;
}

type PlatformKey = 'telegram' | 'feishu' | 'wechat' | 'dingtalk' | 'lark_bridge';
type ConnectionMode = 'qr' | 'manual';
type PanelTab = 'config' | 'stats' | 'permissions' | 'logs';

interface PlatformField {
  key: string;
  labelKey: string;
  example?: string;
  placeholderKey?: string;
  type?: string;
}

interface PlatformMeta {
  key: PlatformKey;
  color: string;
  bgColor: string;
  borderColor: string;
  accentColor: string;
  lightBg: string;
  fields: PlatformField[];
}

const PLATFORMS: PlatformMeta[] = [
  {
    key: 'telegram',
    color: 'text-[#2AABEE]',
    bgColor: 'bg-[#2AABEE]/5',
    borderColor: 'border-[#2AABEE]/20',
    accentColor: '#2AABEE',
    lightBg: 'bg-[#2AABEE]/10',
    fields: [
      { key: 'token', labelKey: 'botToken', example: '123456:ABC-DEF...' },
      { key: 'webhook_url', labelKey: 'optionalWebhook', example: 'https://your-server.com/webhook' },
    ],
  },
  {
    key: 'feishu',
    color: 'text-[#3370FF]',
    bgColor: 'bg-[#3370FF]/5',
    borderColor: 'border-[#3370FF]/20',
    accentColor: '#3370FF',
    lightBg: 'bg-[#3370FF]/10',
    fields: [
      { key: 'webhook_url', labelKey: 'webhook', example: 'https://open.feishu.cn/open-apis/bot/v2/hook/...' },
      { key: 'token', labelKey: 'optionalToken', placeholderKey: 'verificationToken' },
    ],
  },
  {
    key: 'wechat',
    color: 'text-[#07C160]',
    bgColor: 'bg-[#07C160]/5',
    borderColor: 'border-[#07C160]/20',
    accentColor: '#07C160',
    lightBg: 'bg-[#07C160]/10',
    fields: [
      { key: 'webhook_url', labelKey: 'webhook', example: 'https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=...' },
      { key: 'token', labelKey: 'optionalToken', placeholderKey: 'corpSecret' },
    ],
  },
  {
    key: 'dingtalk',
    color: 'text-[#0089FF]',
    bgColor: 'bg-[#0089FF]/5',
    borderColor: 'border-[#0089FF]/20',
    accentColor: '#0089FF',
    lightBg: 'bg-[#0089FF]/10',
    fields: [
      { key: 'webhook_url', labelKey: 'webhook', example: 'https://oapi.dingtalk.com/robot/send?access_token=...' },
      { key: 'token', labelKey: 'optionalToken', placeholderKey: 'accessToken' },
    ],
  },
  {
    key: 'lark_bridge',
    color: 'text-[#3370FF]',
    bgColor: 'bg-[#3370FF]/5',
    borderColor: 'border-[#3370FF]/20',
    accentColor: '#3370FF',
    lightBg: 'bg-[#3370FF]/10',
    fields: [],
  },
];

const STATUS_CONFIG: Record<string, { label: string; color: string; bg: string; border: string; icon: React.ReactNode }> = {
  connected: {
    label: 'customize.connected',
    color: 'text-green-500',
    bg: 'bg-green-500/10',
    border: 'border-green-500/20',
    icon: <CheckCircle2 size={12} />,
  },
  connecting: {
    label: 'imIntegration.connecting',
    color: 'text-amber-500',
    bg: 'bg-amber-500/10',
    border: 'border-amber-500/20',
    icon: <Loader2 size={12} className="animate-spin" />,
  },
  disconnected: {
    label: 'mcp.disconnected',
    color: 'text-deepseek-textSecondary',
    bg: 'bg-deepseek-hover',
    border: 'border-deepseek-border',
    icon: <Unlink size={12} />,
  },
  error: {
    label: 'imIntegration.connectionError',
    color: 'text-red-500',
    bg: 'bg-red-500/10',
    border: 'border-red-500/20',
    icon: <XCircle size={12} />,
  },
};

const PERMISSION_ICONS: Record<ImPermissionMode, React.ReactNode> = {
  open: <Unlock size={14} />,
  whitelist: <Shield size={14} />,
  pairing_code: <KeyRound size={14} />,
};

const TAB_ICONS: Record<PanelTab, React.ReactNode> = {
  config: <Settings size={13} />,
  stats: <BarChart3 size={13} />,
  permissions: <Shield size={13} />,
  logs: <FileText size={13} />,
};

const IMIntegrationPanel: React.FC<IMIntegrationPanelProps> = ({ onClose }) => {
  const { t, locale } = useI18n();
  const platformName = (key: PlatformKey) => key === 'telegram' ? 'Telegram' : t(`imIntegration.platform.${key}`);
  const [connections, setConnections] = useState<ImConnectionInfo[]>([]);
  const [connectionStatuses, setConnectionStatuses] = useState<Record<string, ImConnectionStatus>>({});
  const [messageStats, setMessageStats] = useState<Record<string, ImMessageStats>>({});
  const [permissionModes, setPermissionModes] = useState<Record<string, ImPermissionMode>>({});
  const [pairingRequests, setPairingRequests] = useState<Record<string, ImPairingRequest[]>>({});
  const [errorLogs, setErrorLogs] = useState<Record<string, ImErrorLog[]>>({});
  const [loading, setLoading] = useState<Record<string, boolean>>({});
  const [expandedPlatform, setExpandedPlatform] = useState<PlatformKey | null>(null);
  const [activeTab, setActiveTab] = useState<Record<string, PanelTab>>({});
  const [connectionMode, setConnectionMode] = useState<Record<string, ConnectionMode>>({});
  const [configForms, setConfigForms] = useState<Record<PlatformKey, Record<string, string>>>({
    telegram: { token: '', webhook_url: '' },
    feishu: { token: '', webhook_url: '' },
    wechat: { token: '', webhook_url: '' },
    dingtalk: { token: '', webhook_url: '' },
    lark_bridge: {},
  });
  const [sendForms, setSendForms] = useState<Record<PlatformKey, { chatId: string; message: string }>>({
    telegram: { chatId: '', message: '' },
    feishu: { chatId: '', message: '' },
    wechat: { chatId: '', message: '' },
    dingtalk: { chatId: '', message: '' },
    lark_bridge: { chatId: '', message: '' },
  });
  const [sending, setSending] = useState<Record<string, boolean>>({});
  const [qrCodeUrl, setQrCodeUrl] = useState<Record<string, string>>({});
  const [qrCodeSvg, setQrCodeSvg] = useState<Record<string, string>>({});
  const [wechatLoginState, setWechatLoginState] = useState<ImAuthState | null>(null);
  const wechatPollRef = useRef<number | null>(null);
  const [pairingCode, setPairingCode] = useState<Record<string, string>>({});
  const [bridgePort, setBridgePort] = useState(30085);
  const [bridgeInstances, setBridgeInstances] = useState<BridgeInstanceInfo[]>([]);
  const [bridgeLoading, setBridgeLoading] = useState(false);
  const [bridgeActionLoading, setBridgeActionLoading] = useState(false);
  const [bridgeCredentials, setBridgeCredentials] = useState<FeishuCredentials | null>(null);
  const [credentialLoading, setCredentialLoading] = useState(false);
  const [qrAuthUrl, setQrAuthUrl] = useState<string | null>(null);
  const [qrAuthLoading, setQrAuthLoading] = useState(false);
  const [qrAuthStatus, setQrAuthStatus] = useState<string>('idle'); // idle | scanning | completed | failed
  const [feishuConnected, setFeishuConnected] = useState(false);

  useEffect(() => {
    detectBridgePort().then(port => setBridgePort(port));
  }, []);

  // Detect lark-channel-bridge on mount
  useEffect(() => {
    loadBridgeStatus();
    loadCredentials();
  }, []);
  const [copied, setCopied] = useState<Record<string, boolean>>({});
  const [error, setError] = useState<{ key: string; platform?: PlatformKey; detail?: string } | null>(null);
  const errorMessage = error && t(`imIntegration.errors.${error.key}`, error.platform ? { platform: platformName(error.platform) } : undefined);
  const [showAllLogs, setShowAllLogs] = useState<Record<string, boolean>>({});
  const pollingRef = useRef<ReturnType<typeof setInterval> | null>(null);

  const loadBridgeStatus = useCallback(async () => {
    setBridgeLoading(true);
    try {
      const instances = await bridgeAPI.detect();
      setBridgeInstances(instances);
    } catch (e) {
      console.error('Bridge detect failed:', e);
      setBridgeInstances([]);
    } finally {
      setBridgeLoading(false);
    }
  }, []);

  const handleBridgeStart = useCallback(async () => {
    setBridgeActionLoading(true);
    setError(null);
    try {
      await bridgeAPI.start();
      await new Promise(r => setTimeout(r, 3000));
      await loadBridgeStatus();
    } catch (e: unknown) {
      setError({ key: 'bridgeStart', detail: e?.toString() });
    } finally {
      setBridgeActionLoading(false);
    }
  }, [loadBridgeStatus]);

  const handleBridgeStop = useCallback(async (inst: BridgeInstanceInfo) => {
    setBridgeActionLoading(true);
    setError(null);
    try {
      await bridgeAPI.stop(inst.app_id || undefined);
      await new Promise(r => setTimeout(r, 2000));
      await loadBridgeStatus();
    } catch (e: unknown) {
      setError({ key: 'bridgeStop', detail: e?.toString() });
    } finally {
      setBridgeActionLoading(false);
    }
  }, [loadBridgeStatus]);

  // Detect bridge credentials on mount
  const loadCredentials = useCallback(async () => {
    setCredentialLoading(true);
    try {
      const creds = await bridgeAPI.getCredentials();
      setBridgeCredentials(creds);
    } catch (e) {
      console.error('Credential detect failed:', e);
      setBridgeCredentials(null);
    } finally {
      setCredentialLoading(false);
    }
  }, []);

  const handleQrAuthStart = useCallback(async () => {
    setQrAuthLoading(true);
    setQrAuthStatus('scanning');
    setError(null);
    try {
      const url = await bridgeAPI.startAuth();
      setQrAuthUrl(url);
      // Poll for completion
      const poll = setInterval(async () => {
        try {
          const creds = await bridgeAPI.completeAuth();
          if (creds) {
            setBridgeCredentials(creds);
            setQrAuthStatus('completed');
            clearInterval(poll);
          }
        } catch {}
      }, 3000);
      // Timeout after 10 minutes
      setTimeout(() => { clearInterval(poll); setQrAuthStatus('failed'); }, 600000);
    } catch (e: unknown) {
      setError({ key: 'auth', detail: e?.toString() });
      setQrAuthStatus('failed');
    } finally {
      setQrAuthLoading(false);
    }
  }, []);

  const loadConnections = useCallback(async () => {
    try {
      const conns = await imAPI.listConnections();
      setConnections(conns);
      for (const conn of conns) {
        const key = conn.platform as PlatformKey;
        setConfigForms(prev => ({
          ...prev,
          [key]: {
            webhook_url: conn.config.webhook_url || '',
            token: conn.config.token || '',
          },
        }));
      }
    } catch (e) {
      console.error('[IM] Failed to load connections:', e);
    }
  }, []);

  const loadConnectionStatuses = useCallback(async () => {
    try {
      const statuses: Record<string, ImConnectionStatus> = {};
      for (const platform of PLATFORMS) {
        const status = await imAPI.getConnectionStatus(platform.key);
        statuses[platform.key] = status;
      }
      setConnectionStatuses(statuses);
    } catch (e) {
      console.error('[IM] Failed to load connection statuses:', e);
    }
  }, []);

  const loadMessageStats = useCallback(async () => {
    try {
      const stats = await imAPI.getMessageStats();
      const statsMap: Record<string, ImMessageStats> = {};
      for (const stat of stats) {
        statsMap[stat.platform] = stat;
      }
      setMessageStats(statsMap);
    } catch (e) {
      console.error('[IM] Failed to load message stats:', e);
    }
  }, []);

  const loadPermissionModes = useCallback(async () => {
    try {
      const modes: Record<string, ImPermissionMode> = {};
      for (const platform of PLATFORMS) {
        const result = await imAPI.getPermissionMode(platform.key);
        modes[platform.key] = result.mode;
      }
      setPermissionModes(modes);
    } catch (e) {
      console.error('[IM] Failed to load permission modes:', e);
    }
  }, []);

  const loadPairingRequests = useCallback(async () => {
    try {
      const requests: Record<string, ImPairingRequest[]> = {};
      for (const platform of PLATFORMS) {
        const reqs = await imAPI.getPendingPairingRequests(platform.key);
        requests[platform.key] = reqs;
      }
      setPairingRequests(requests);
    } catch (e) {
      console.error('[IM] Failed to load pairing requests:', e);
    }
  }, []);

  const loadErrorLogs = useCallback(async () => {
    try {
      const logs = await imAPI.getErrorLogs();
      const logsMap: Record<string, ImErrorLog[]> = {};
      for (const log of logs) {
        if (!logsMap[log.platform]) logsMap[log.platform] = [];
        logsMap[log.platform].push(log);
      }
      setErrorLogs(logsMap);
    } catch (e) {
      console.error('[IM] Failed to load error logs:', e);
    }
  }, []);

  useEffect(() => {
    loadConnections();
    loadConnectionStatuses();
    loadMessageStats();
    loadPermissionModes();
    loadPairingRequests();
    loadErrorLogs();

    pollingRef.current = setInterval(() => {
      loadConnectionStatuses();
      loadMessageStats();
      loadPairingRequests();
    }, 10000);

    return () => {
      if (pollingRef.current) clearInterval(pollingRef.current);
    };
  }, [loadConnections, loadConnectionStatuses, loadMessageStats, loadPermissionModes, loadPairingRequests, loadErrorLogs]);

  const getConnection = (platform: string): ImConnectionInfo | undefined => {
    return connections.find(c => c.platform === platform);
  };

  const getConnectionStatus = (platform: string): ImConnectionStatus | undefined => {
    return connectionStatuses[platform];
  };

  const isConnected = (platform: string): boolean => {
    const status = getConnectionStatus(platform);
    return status?.status === 'connected';
  };

  const handleConnect = async (platform: PlatformKey) => {
    const form = configForms[platform];
    setLoading(prev => ({ ...prev, [platform]: true }));
    setError(null);
    try {
      const config: ImPlatformConfig = {
        webhook_url: form.webhook_url || '',
        token: form.token || '',
      };
      await imAPI.connectPlatform(platform, config);
      await loadConnections();
      await loadConnectionStatuses();
    } catch (e: unknown) {
      setError({ key: 'connect', platform, detail: e?.toString() });
    } finally {
      setLoading(prev => ({ ...prev, [platform]: false }));
    }
  };

  const handleDisconnect = async (platform: PlatformKey) => {
    setLoading(prev => ({ ...prev, [platform]: true }));
    setError(null);
    try {
      await imAPI.disconnectPlatform(platform);
      await loadConnections();
      await loadConnectionStatuses();
    } catch (e: unknown) {
      setError({ key: 'disconnect', platform, detail: e?.toString() });
    } finally {
      setLoading(prev => ({ ...prev, [platform]: false }));
    }
  };

  const handleSendMessage = async (platform: PlatformKey) => {
    const form = sendForms[platform];
    if (!form.chatId.trim() || !form.message.trim()) return;
    setSending(prev => ({ ...prev, [platform]: true }));
    setError(null);
    try {
      await imAPI.sendMessage(platform, form.chatId, form.message);
      setSendForms(prev => ({
        ...prev,
        [platform]: { chatId: prev[platform].chatId, message: '' },
      }));
    } catch (e: unknown) {
      setError({ key: 'send', platform, detail: e?.toString() });
    } finally {
      setSending(prev => ({ ...prev, [platform]: false }));
    }
  };

  useEffect(() => {
    return () => {
      if (wechatPollRef.current !== null) {
        window.clearInterval(wechatPollRef.current);
      }
    };
  }, []);

  const handleGenerateQr = async (platform: PlatformKey) => {
    setLoading(prev => ({ ...prev, [`${platform}_qr`]: true }));
    setError(null);
    try {
      if (platform === 'wechat') {
        if (wechatPollRef.current !== null) {
          window.clearInterval(wechatPollRef.current);
          wechatPollRef.current = null;
        }
        const res = await startImChannelLogin('wechat');
        if (res.status !== 'ok') {
          setError({ key: 'wechatLogin', detail: res.message });
          return;
        }
        const st = res.auth_state ?? null;
        setWechatLoginState(st);
        if (st && st.state === 'qr_ready') {
          setQrCodeUrl(prev => ({ ...prev, wechat: st.qr_content }));
          if (st.qr_svg) {
            setQrCodeSvg(prev => ({
              ...prev,
              wechat: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(st.qr_svg!)}`,
            }));
          }
        }
        wechatPollRef.current = window.setInterval(async () => {
          try {
            const poll = await getImChannelLoginStatus('wechat');
            const cur = poll.auth_state ?? null;
            setWechatLoginState(cur);
            if (cur?.state === 'qr_ready') {
              setQrCodeUrl(prev => ({ ...prev, wechat: cur.qr_content }));
              if (cur.qr_svg) {
                setQrCodeSvg(prev => ({
                  ...prev,
                  wechat: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(cur.qr_svg!)}`,
                }));
              }
            } else if (cur?.state === 'connected' || cur?.state === 'error' || cur?.state === 'disconnected') {
              if (wechatPollRef.current !== null) {
                window.clearInterval(wechatPollRef.current);
                wechatPollRef.current = null;
              }
              // The connected state itself is rendered from wechatLoginState.
              if (cur.state === 'connected') {
                setError(null);
              } else if (cur.state === 'error') {
                setError({ key: 'wechatLogin', detail: cur.message });
              }
            }
          } catch {
            // ignore transient poll errors
          }
        }, 2000);
        return;
      }
      const result = await imAPI.generateQrCode(platform);
      setQrCodeUrl(prev => ({ ...prev, [platform]: result.qr_url }));
    } catch (e: unknown) {
      setError({ key: 'qr', platform, detail: e?.toString() });
    } finally {
      setLoading(prev => ({ ...prev, [`${platform}_qr`]: false }));
    }
  };

  const handleSetPermissionMode = async (platform: PlatformKey, mode: ImPermissionMode) => {
    setLoading(prev => ({ ...prev, [`${platform}_perm`]: true }));
    try {
      await imAPI.setPermissionMode(platform, mode);
      setPermissionModes(prev => ({ ...prev, [platform]: mode }));
    } catch (e: unknown) {
      setError({ key: 'permissions', platform, detail: e?.toString() });
    } finally {
      setLoading(prev => ({ ...prev, [`${platform}_perm`]: false }));
    }
  };

  const handleGeneratePairingCode = async (platform: PlatformKey) => {
    setLoading(prev => ({ ...prev, [`${platform}_pair`]: true }));
    try {
      const result = await imAPI.generatePairingCode(platform, 'current_user');
      setPairingCode(prev => ({ ...prev, [platform]: result.code }));
    } catch (e: unknown) {
      setError({ key: 'pairingCode', platform, detail: e?.toString() });
    } finally {
      setLoading(prev => ({ ...prev, [`${platform}_pair`]: false }));
    }
  };

  const handleApproveRequest = async (platform: PlatformKey, userId: string) => {
    setLoading(prev => ({ ...prev, [`${platform}_approve_${userId}`]: true }));
    try {
      await imAPI.approvePairingRequest(platform, userId);
      await loadPairingRequests();
    } catch (e: unknown) {
      setError({ key: 'approve', platform, detail: e?.toString() });
    } finally {
      setLoading(prev => ({ ...prev, [`${platform}_approve_${userId}`]: false }));
    }
  };

  const handleRejectRequest = async (platform: PlatformKey, userId: string) => {
    setLoading(prev => ({ ...prev, [`${platform}_reject_${userId}`]: true }));
    try {
      await imAPI.rejectPairingRequest(platform, userId);
      await loadPairingRequests();
    } catch (e: unknown) {
      setError({ key: 'reject', platform, detail: e?.toString() });
    } finally {
      setLoading(prev => ({ ...prev, [`${platform}_reject_${userId}`]: false }));
    }
  };

  const handleConfigChange = (platform: PlatformKey, fieldKey: string, value: string) => {
    setConfigForms(prev => ({
      ...prev,
      [platform]: { ...prev[platform], [fieldKey]: value },
    }));
  };

  const handleSendFormChange = (platform: PlatformKey, field: 'chatId' | 'message', value: string) => {
    setSendForms(prev => ({
      ...prev,
      [platform]: { ...prev[platform], [field]: value },
    }));
  };

  const toggleExpand = (platform: PlatformKey) => {
    setExpandedPlatform(prev => (prev === platform ? null : platform));
  };

  const setTab = (platform: PlatformKey, tab: PanelTab) => {
    setActiveTab(prev => ({ ...prev, [platform]: tab }));
  };

  const setMode = (platform: PlatformKey, mode: ConnectionMode) => {
    setConnectionMode(prev => ({ ...prev, [platform]: mode }));
  };

  const copyToClipboard = async (text: string, key: string) => {
    if (await copyText(text)) {
      setCopied(prev => ({ ...prev, [key]: true }));
      setTimeout(() => setCopied(prev => ({ ...prev, [key]: false })), 2000);
    }
  };

  const renderStatusBadge = (platformKey: PlatformKey) => {
    if (platformKey === 'lark_bridge') {
      const running = bridgeInstances.some(i => i.running);
      return (
        <span className={`flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full border ${
          running
            ? 'bg-green-500/10 text-green-500 border-green-500/20'
            : 'bg-deepseek-hover text-deepseek-textSecondary border-deepseek-border'
        }`}>
          {running ? <CheckCircle2 size={12} /> : <Unlink size={12} />}
          {running ? t('customize.connected') : t('imIntegration.notRunning')}
        </span>
      );
    }
    const status = getConnectionStatus(platformKey);
    const statusKey = status?.status || 'disconnected';
    const config = STATUS_CONFIG[statusKey] || STATUS_CONFIG.disconnected;

    return (
      <span className={`flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full ${config.bg} ${config.color} ${config.border} border`}>
        {config.icon}
        {t(config.label)}
      </span>
    );
  };

  const renderConfigTab = (platformMeta: PlatformMeta) => {
    const platformKey = platformMeta.key;
    const connected = isConnected(platformKey);
    const isLoading = loading[platformKey] || false;
    const mode = connectionMode[platformKey] || 'manual';
    const qrLoading = loading[`${platformKey}_qr`] || false;

    return (
      <div className="space-y-3 animate-fade-in">
        <div className="flex bg-deepseek-hover rounded-lg p-0.5">
          <button
            onClick={() => setMode(platformKey, 'qr')}
            className={`flex-1 flex items-center justify-center gap-1.5 py-1.5 rounded-md text-[11px] font-medium transition-all ${
              mode === 'qr'
                ? 'bg-deepseek-bg text-deepseek-text shadow-sm'
                : 'text-deepseek-textSecondary hover:text-deepseek-text'
            }`}
          >
            <QrCode size={12} />
            {t('imIntegration.qrSetup')}
          </button>
          <button
            onClick={() => setMode(platformKey, 'manual')}
            className={`flex-1 flex items-center justify-center gap-1.5 py-1.5 rounded-md text-[11px] font-medium transition-all ${
              mode === 'manual'
                ? 'bg-deepseek-bg text-deepseek-text shadow-sm'
                : 'text-deepseek-textSecondary hover:text-deepseek-text'
            }`}
          >
            <KeyRound size={12} />
            {t('imIntegration.manualSetup')}
          </button>
        </div>

        {mode === 'qr' ? (
          <div className="space-y-3">
            <div className="flex flex-col items-center gap-3 py-3">
              {qrCodeSvg[platformKey] || qrCodeUrl[platformKey] ? (
                <div className="relative">
                  <div className="w-44 h-44 rounded-xl border-2 border-deepseek-border bg-white p-2 flex items-center justify-center overflow-hidden">
                    {qrCodeSvg[platformKey] ? (
                      <img
                        src={qrCodeSvg[platformKey]}
                        alt={t('imIntegration.qrAlt', { platform: platformName(platformKey) })}
                        className="w-full h-full object-contain"
                      />
                    ) : (
                      <QrCode size={120} className="text-deepseek-text" />
                    )}
                  </div>
                  <div className="absolute -bottom-1 -right-1 w-6 h-6 rounded-full bg-deepseek-bg border border-deepseek-border flex items-center justify-center">
                    <PlatformIcon platform={platformKey} size={14} />
                  </div>
                </div>
              ) : (
                <div className="w-40 h-40 rounded-xl border-2 border-dashed border-deepseek-border bg-deepseek-hover flex flex-col items-center justify-center gap-2">
                  <QrCode size={32} className="text-deepseek-textSecondary/40" />
                  <span className="text-[10px] text-deepseek-textSecondary">{t('imIntegration.qrEmpty')}</span>
                </div>
              )}
              <button
                onClick={() => handleGenerateQr(platformKey)}
                disabled={qrLoading}
                className="btn btn-secondary gap-1.5 text-[11px]"
              >
                {qrLoading ? <Loader2 size={12} className="animate-spin" /> : <RefreshCw size={12} />}
                {t('imIntegration.generateQr')}
              </button>
              {qrCodeUrl[platformKey] && (
                <p className="text-[10px] text-deepseek-textSecondary text-center">
                  {platformKey === 'wechat' && wechatLoginState?.state === 'qr_scanned'
                    ? t('imIntegration.confirmWechat')
                    : platformKey === 'wechat' && wechatLoginState?.state === 'connected'
                      ? t('imIntegration.connectedAccount', { name: wechatLoginState.display_name || wechatLoginState.account_id })
                      : t('imIntegration.scanWith', { platform: platformName(platformKey) })}
                </p>
              )}
              {platformKey === 'wechat' && wechatLoginState?.state === 'connected' && (
                <button
                  onClick={() => void disconnectImChannel('wechat').then(() => {
                    setWechatLoginState({ state: 'disconnected' });
                    setQrCodeSvg(prev => { const n = { ...prev }; delete n.wechat; return n; });
                    setQrCodeUrl(prev => { const n = { ...prev }; delete n.wechat; return n; });
                  })}
                  className="btn btn-secondary text-[10px]"
                >
                  {t('imIntegration.disconnectWechat')}
                </button>
              )}
              {platformKey === 'wechat' && wechatPollRef.current !== null && (
                <button
                  onClick={() => {
                    if (wechatPollRef.current !== null) {
                      window.clearInterval(wechatPollRef.current);
                      wechatPollRef.current = null;
                    }
                    void cancelImChannelLogin('wechat');
                    setWechatLoginState({ state: 'disconnected' });
                  }}
                  className="btn btn-secondary text-[10px]"
                >
                  {t('imIntegration.cancelScan')}
                </button>
              )}
            </div>
          </div>
        ) : (
          <div className="space-y-2.5">
            {platformMeta.fields.map((field: PlatformField) => (
              <div key={field.key}>
                <label htmlFor={`im-${platformKey}-${field.key}`} className="block text-[11px] font-medium text-deepseek-textSecondary mb-1.5">
                  {t(`imIntegration.fields.${field.labelKey}`)}
                </label>
                <input
                  id={`im-${platformKey}-${field.key}`}
                  type={field.type || 'text'}
                  value={configForms[platformKey][field.key] || ''}
                  onChange={e => handleConfigChange(platformKey, field.key, e.target.value)}
                  placeholder={field.placeholderKey ? t(`imIntegration.fields.${field.placeholderKey}`) : field.example}
                  disabled={connected}
                  className="field-control w-full text-[12px]"
                />
              </div>
            ))}

            <div className="flex gap-2 pt-1">
              {connected ? (
                <button
                  onClick={() => handleDisconnect(platformKey)}
                  disabled={isLoading}
                  className="btn btn-secondary gap-1.5 text-[12px]"
                >
                  <Unlink size={12} />
                  {t('customize.disconnect')}
                </button>
              ) : (
                <button
                  onClick={() => handleConnect(platformKey)}
                  disabled={isLoading}
                  className="btn btn-primary gap-1.5 text-[12px]"
                >
                  <Link2 size={12} />
                  {t('customize.connect')}
                </button>
              )}
            </div>
          </div>
        )}

        {connected && (
          <div className="space-y-2.5 pt-2 border-t border-deepseek-border/30">
            <div className="text-[11px] font-medium text-deepseek-textSecondary mb-1">{t('imIntegration.sendMessage')}</div>
            <input
              type="text"
              value={sendForms[platformKey].chatId}
              onChange={e => handleSendFormChange(platformKey, 'chatId', e.target.value)}
              placeholder={t('imIntegration.fields.chatId')}
              aria-label={t('imIntegration.fields.chatId')}
              className="field-control w-full text-[12px]"
            />
            <div className="flex gap-2">
              <input
                type="text"
                value={sendForms[platformKey].message}
                onChange={e => handleSendFormChange(platformKey, 'message', e.target.value)}
                placeholder={t('imIntegration.fields.message')}
                aria-label={t('imIntegration.fields.message')}
                className="field-control flex-1 text-[12px]"
                onKeyDown={e => {
                  if (e.key === 'Enter' && !e.shiftKey) {
                    e.preventDefault();
                    handleSendMessage(platformKey);
                  }
                }}
              />
              <button
                onClick={() => handleSendMessage(platformKey)}
                disabled={sending[platformKey] || !sendForms[platformKey].chatId.trim() || !sendForms[platformKey].message.trim()}
                aria-label={t('imIntegration.sendMessage')}
                className="btn btn-primary w-9 h-9"
              >
                {sending[platformKey] ? <Loader2 size={14} className="animate-spin" /> : <Send size={14} />}
              </button>
            </div>
          </div>
        )}
      </div>
    );
  };

  const renderStatsTab = (platformMeta: PlatformMeta) => {
    const platformKey = platformMeta.key;
    const stats = messageStats[platformKey];

    return (
      <div className="space-y-3 animate-fade-in">
        <div className="grid grid-cols-2 gap-2">
          <div className={`rounded-lg border ${platformMeta.borderColor} ${platformMeta.bgColor} p-3`}>
            <div className="flex items-center gap-1.5 mb-1.5">
              <MessageSquare size={12} className={platformMeta.color} />
              <span className="text-[10px] text-deepseek-textSecondary font-medium">{t('adminPages.dashboard.messages')}</span>
            </div>
            <span className="text-[20px] font-bold text-deepseek-text">{stats?.today_messages ?? 0}</span>
          </div>
          <div className={`rounded-lg border ${platformMeta.borderColor} ${platformMeta.bgColor} p-3`}>
            <div className="flex items-center gap-1.5 mb-1.5">
              <Users size={12} className={platformMeta.color} />
              <span className="text-[10px] text-deepseek-textSecondary font-medium">{t('adminPages.dashboard.activeUsers')}</span>
            </div>
            <span className="text-[20px] font-bold text-deepseek-text">{stats?.active_users ?? 0}</span>
          </div>
        </div>
        <div className={`rounded-lg border ${platformMeta.borderColor} ${platformMeta.bgColor} p-3`}>
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-1.5">
              <BarChart3 size={12} className={platformMeta.color} />
              <span className="text-[10px] text-deepseek-textSecondary font-medium">{t('imIntegration.totalMessages')}</span>
            </div>
            <span className="text-[16px] font-semibold text-deepseek-text">{stats?.total_messages ?? 0}</span>
          </div>
        </div>
        {stats?.updated_at && (
          <p className="text-[10px] text-deepseek-textSecondary/60 text-right">
            {t('imIntegration.updatedAt', { time: new Date(stats.updated_at).toLocaleTimeString(locale) })}
          </p>
        )}
      </div>
    );
  };

  const renderPermissionsTab = (platformMeta: PlatformMeta) => {
    const platformKey = platformMeta.key;
    const currentMode = permissionModes[platformKey] || 'open';
    const permLoading = loading[`${platformKey}_perm`] || false;
    const pairLoading = loading[`${platformKey}_pair`] || false;
    const requests = pairingRequests[platformKey] || [];
    const code = pairingCode[platformKey];

    return (
      <div className="space-y-3 animate-fade-in">
        <div className="space-y-1.5">
          <label className="text-[11px] font-medium text-deepseek-textSecondary">{t('imIntegration.access.mode')}</label>
          <div className="space-y-1.5">
            {(Object.keys(PERMISSION_ICONS) as ImPermissionMode[]).map(mode => {
              const isActive = currentMode === mode;
              return (
                <button
                  key={mode}
                  onClick={() => handleSetPermissionMode(platformKey, mode)}
                  disabled={permLoading}
                  className={`w-full flex items-center gap-2.5 px-3 py-2.5 rounded-lg border text-left transition-all ${
                    isActive
                      ? `${platformMeta.borderColor} ${platformMeta.bgColor}`
                      : 'border-deepseek-border bg-deepseek-bg hover:bg-deepseek-hover'
                  }`}
                >
                  <div className={`${isActive ? platformMeta.color : 'text-deepseek-textSecondary'}`}>
                    {PERMISSION_ICONS[mode]}
                  </div>
                  <div className="flex-1 min-w-0">
                    <div className={`text-[12px] font-medium ${isActive ? 'text-deepseek-text' : 'text-deepseek-textSecondary'}`}>
                      {t(`imIntegration.access.${mode}.label`)}
                    </div>
                    <div className="text-[10px] text-deepseek-textSecondary/70">{t(`imIntegration.access.${mode}.description`)}</div>
                  </div>
                  {isActive && <CheckCircle2 size={14} className={platformMeta.color} />}
                </button>
              );
            })}
          </div>
        </div>

        {currentMode === 'pairing_code' && (
          <div className="space-y-2 pt-2 border-t border-deepseek-border/30">
            <div className="flex items-center justify-between">
              <label className="text-[11px] font-medium text-deepseek-textSecondary">{t('imIntegration.access.pairing_code.label')}</label>
              <button
                onClick={() => handleGeneratePairingCode(platformKey)}
                disabled={pairLoading}
                className="btn btn-secondary gap-1 text-[10px]"
              >
                {pairLoading ? <Loader2 size={10} className="animate-spin" /> : <RefreshCw size={10} />}
                {t('imIntegration.generatePairing')}
              </button>
            </div>
            {code && (
              <div className="flex items-center gap-2">
                <div className={`flex-1 px-3 py-2 rounded-lg ${platformMeta.lightBg} border ${platformMeta.borderColor} text-center`}>
                  <span className="text-[18px] font-mono font-bold tracking-widest text-deepseek-text">{code}</span>
                </div>
                <button
                  onClick={() => copyToClipboard(code, `${platformKey}_pair`)}
                  aria-label={t('imIntegration.copyPairing')}
                  className="btn btn-secondary p-2"
                >
                  {copied[`${platformKey}_pair`] ? <Check size={14} className="text-green-500" /> : <Copy size={14} />}
                </button>
              </div>
            )}
          </div>
        )}

        {requests.length > 0 && (
          <div className="space-y-2 pt-2 border-t border-deepseek-border/30">
            <div className="flex items-center justify-between">
              <label className="text-[11px] font-medium text-deepseek-textSecondary">{t('imIntegration.pendingRequests')}</label>
              <span className="text-[10px] px-1.5 py-0.5 rounded-full bg-amber-500/10 text-amber-500 font-medium">
                {requests.length}
              </span>
            </div>
            <div className="space-y-1.5 max-h-40 overflow-y-auto sidebar-scroll">
              {requests.map(req => (
                <div key={req.id} className="flex items-center gap-2 px-2.5 py-2 rounded-lg bg-deepseek-hover border border-deepseek-border/50">
                  <div className="w-6 h-6 rounded-full bg-deepseek-accent/20 flex items-center justify-center flex-shrink-0">
                    <Users size={12} className="text-deepseek-accent" />
                  </div>
                  <div className="flex-1 min-w-0">
                    <div className="text-[11px] font-medium text-deepseek-text truncate">{req.user_name || req.user_id}</div>
                    <div className="text-[9px] text-deepseek-textSecondary/60">
                      {new Date(req.created_at).toLocaleString(locale)}
                    </div>
                  </div>
                  <div className="flex items-center gap-1">
                    <button
                      onClick={() => handleApproveRequest(platformKey, req.user_id)}
                      disabled={loading[`${platformKey}_approve_${req.user_id}`]}
                      aria-label={t('imIntegration.approveRequest', { name: req.user_name || req.user_id })}
                      className="btn btn-primary p-1"
                    >
                      {loading[`${platformKey}_approve_${req.user_id}`] ? <Loader2 size={12} className="animate-spin" /> : <UserCheck size={12} />}
                    </button>
                    <button
                      onClick={() => handleRejectRequest(platformKey, req.user_id)}
                      disabled={loading[`${platformKey}_reject_${req.user_id}`]}
                      aria-label={t('imIntegration.rejectRequest', { name: req.user_name || req.user_id })}
                      className="btn btn-secondary p-1"
                    >
                      {loading[`${platformKey}_reject_${req.user_id}`] ? <Loader2 size={12} className="animate-spin" /> : <UserX size={12} />}
                    </button>
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}
      </div>
    );
  };

  const renderLogsTab = (platformMeta: PlatformMeta) => {
    const platformKey = platformMeta.key;
    const logs = errorLogs[platformKey] || [];
    const showAll = showAllLogs[platformKey] || false;
    const displayLogs = showAll ? logs : logs.slice(0, 3);

    return (
      <div className="space-y-2 animate-fade-in">
        {logs.length === 0 ? (
          <div className="flex flex-col items-center justify-center py-6 gap-2">
            <CheckCircle2 size={24} className="text-green-500/40" />
            <span className="text-[11px] text-deepseek-textSecondary">{t('imIntegration.logsEmpty')}</span>
          </div>
        ) : (
          <>
            <div className="space-y-1.5 max-h-48 overflow-y-auto sidebar-scroll">
              {displayLogs.map(log => (
                <div key={log.id} className="px-2.5 py-2 rounded-lg bg-red-500/5 border border-red-500/10">
                  <div className="flex items-start gap-1.5">
                    <AlertTriangle size={11} className="text-red-400 mt-0.5 flex-shrink-0" />
                    <div className="flex-1 min-w-0">
                      <div className="text-[11px] text-red-400 font-medium truncate">{log.error}</div>
                      {log.details && (
                        <div className="text-[10px] text-deepseek-textSecondary/60 mt-0.5 line-clamp-2">{log.details}</div>
                      )}
                      <div className="text-[9px] text-deepseek-textSecondary/40 mt-1">
                        {new Date(log.created_at).toLocaleString(locale)}
                      </div>
                    </div>
                  </div>
                </div>
              ))}
            </div>
            {logs.length > 3 && (
              <button
                onClick={() => setShowAllLogs(prev => ({ ...prev, [platformKey]: !prev[platformKey] }))}
                className="btn btn-secondary w-full gap-1 text-[10px]"
              >
                {showAll ? <EyeOff size={10} /> : <Eye size={10} />}
                {showAll ? t('sidebar.showLess') : t('imIntegration.showAllLogs', { count: logs.length })}
              </button>
            )}
          </>
        )}
      </div>
    );
  };

  return (
    <div className="flex flex-col h-full">
      <div className="flex items-center justify-between px-4 py-3 border-b border-deepseek-border flex-shrink-0">
        <div className="flex items-center gap-2.5">
          <div className="w-7 h-7 rounded-lg bg-gradient-to-br from-blue-500/20 to-indigo-500/20 flex items-center justify-center">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" className="text-blue-400">
              <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/>
              <path d="M8 9h8"/>
              <path d="M8 13h5"/>
            </svg>
          </div>
          <h2 className="text-[14px] font-medium text-deepseek-text">{t('imIntegration.title')}</h2>
        </div>
        <button
          onClick={onClose}
          aria-label={t('common.close')}
          className="btn btn-secondary p-1.5"
        >
          <X size={16} />
        </button>
      </div>

      <div className="flex-1 overflow-y-auto p-4 space-y-3 sidebar-scroll">
        {errorMessage && (
          <div role="alert" className="px-3 py-2.5 rounded-lg bg-red-500/10 border border-red-500/20 text-red-400 text-[12px] flex items-center justify-between animate-fade-in">
            <span>{error?.detail ? t('imIntegration.errors.withDetail', { message: errorMessage, detail: error.detail }) : errorMessage}</span>
            <button onClick={() => setError(null)} aria-label={t('sidebar.dismissError')} className="btn btn-secondary p-0.5">
              <X size={12} />
            </button>
          </div>
        )}

        {PLATFORMS.map(platform => {
          const conn = getConnection(platform.key);
          const connected = isConnected(platform.key);
          const isLoading = loading[platform.key] || false;
          const isExpanded = expandedPlatform === platform.key;
          const currentTab = activeTab[platform.key] || 'config';

          return (
            <div
              key={platform.key}
              role="group"
              aria-labelledby={`im-name-${platform.key}`}
              className={`rounded-xl border transition-all duration-300 overflow-hidden ${
                connected
                  ? `${platform.borderColor} ${platform.bgColor}`
                  : 'border-deepseek-border bg-deepseek-bg'
              }`}
            >
              <div
                className="flex items-center justify-between px-4 py-3.5 cursor-pointer hover:bg-deepseek-hover/30 transition-colors"
                onClick={() => toggleExpand(platform.key)}
              >
                <div className="flex items-center gap-3">
                  <PlatformIcon platform={platform.key} size={28} />
                  <div className="flex flex-col gap-0.5">
                    <span id={`im-name-${platform.key}`} className="text-[13px] font-semibold text-deepseek-text">{platformName(platform.key)}</span>
                    {renderStatusBadge(platform.key)}
                  </div>
                </div>
                <div className="flex items-center gap-2">
                  {isLoading && <Loader2 size={14} className="animate-spin text-blue-400" />}
                  <ChevronDown
                    size={14}
                    className={`text-deepseek-textSecondary transition-transform duration-300 ${isExpanded ? 'rotate-180' : ''}`}
                  />
                </div>
              </div>

              <div
                className={`transition-all duration-300 ease-in-out ${
                  isExpanded ? 'max-h-[800px] opacity-100' : 'max-h-0 opacity-0'
                } overflow-hidden`}
              >
                <div className="px-4 pb-4 border-t border-deepseek-border/40">
                  <div className="flex gap-0.5 py-2 -mx-1 overflow-x-auto">
                    {(Object.keys(TAB_ICONS) as PanelTab[]).map(tab => {
                      const isActive = currentTab === tab;
                      return (
                        <button
                          key={tab}
                          onClick={(e) => {
                            e.stopPropagation();
                            setTab(platform.key, tab);
                          }}
                          className={`flex items-center gap-1 px-2.5 py-1.5 rounded-md text-[11px] font-medium whitespace-nowrap transition-all ${
                            isActive
                              ? `${platform.bgColor} ${platform.color} border ${platform.borderColor}`
                              : 'text-deepseek-textSecondary hover:text-deepseek-text hover:bg-deepseek-hover'
                          }`}
                        >
                          {TAB_ICONS[tab]}
                          {t(`imIntegration.tabs.${tab}`)}
                        </button>
                      );
                    })}
                  </div>

                  <div className="pt-1">
                    {platform.key === 'lark_bridge' ? (
                      <div className="space-y-3 animate-fade-in pt-2">
                        {/* Bridge instance status */}
                        {bridgeLoading ? (
                          <div className="flex items-center justify-center py-8 text-deepseek-textSecondary">
                            <Loader2 size={16} className="animate-spin mr-2" />
                            <span className="text-[12px]">{t('imIntegration.bridge.detecting')}</span>
                          </div>
                        ) : (
                          <>
                            {/* Feishu credential status */}
                            {credentialLoading ? (
                              <div className="flex items-center justify-center py-4 text-[12px] text-deepseek-textSecondary">
                                <Loader2 size={14} className="animate-spin mr-2" />
                                {t('imIntegration.bridge.checkingCredentials')}
                              </div>
                            ) : bridgeCredentials ? (
                              <div className="rounded-xl border border-green-500/20 bg-green-500/5 p-4 space-y-2">
                                <div className="flex items-center gap-2">
                                  <CheckCircle2 size={16} className="text-green-500" />
                                  <span className="text-[13px] font-semibold text-deepseek-text">{t('imIntegration.bridge.credentialsReady')}</span>
                                </div>
                                <div className="text-[11px] text-deepseek-textSecondary space-y-1">
                                  <div><span className="font-mono text-deepseek-text">{t('imIntegration.bridge.credentialId', { id: bridgeCredentials.app_id })}</span></div>
                                  <div>{t('imIntegration.bridge.tenant', { tenant: bridgeCredentials.tenant })}</div>
                                </div>
                                <button
                                  className="btn btn-primary gap-1.5 text-[12px]"
                                  onClick={() => {
                                    imAPI.connectPlatform('feishu', {
                                      webhook_url: '',
                                      token: '',
                                      extra: {
                                        app_id: bridgeCredentials.app_id,
                                        app_secret: bridgeCredentials.app_secret,
                                      },
                                    }).then(() => {
                                      setFeishuConnected(true);
                                      loadConnectionStatuses();
                                    }).catch((e: unknown) => setError({ key: 'connect', platform: 'feishu', detail: e?.toString() }));
                                  }}
                                >
                                  <Send size={14} />
                                  {t('imIntegration.bridge.connectCredentials')}
                                </button>
                              </div>
                            ) : qrAuthStatus === 'scanning' ? (
                              <div className="flex flex-col items-center gap-3 py-6">
                                <QrCode size={64} className="text-deepseek-text" />
                                <span className="text-[12px] text-deepseek-textSecondary text-center max-w-[220px]">
                                  {qrAuthUrl
                                    ? t('imIntegration.bridge.openLink')
                                    : t('imIntegration.bridge.generatingQr')}
                                </span>
                                {qrAuthUrl && (
                                  <div className="text-[10px] bg-deepseek-hover px-3 py-2 rounded-lg break-all text-deepseek-textSecondary font-mono text-center max-w-full">
                                    {qrAuthUrl}
                                  </div>
                                )}
                                {qrAuthLoading && <Loader2 size={16} className="animate-spin text-blue-400" />}
                              </div>
                            ) : qrAuthStatus === 'completed' ? (
                              <div className="rounded-xl border border-green-500/20 bg-green-500/5 p-4 text-center space-y-2">
                                <CheckCircle2 size={24} className="text-green-500 mx-auto" />
                                <span className="text-[13px] text-deepseek-text font-semibold">{t('imIntegration.bridge.authorized')}</span>
                              </div>
                            ) : (
                              <div className="flex flex-col items-center gap-3 py-6">
                                <span className="text-[12px] text-deepseek-textSecondary text-center">
                                  {t('imIntegration.bridge.noCredentials')}
                                </span>
                                <span className="text-[11px] text-deepseek-textSecondary/60 text-center max-w-[240px]">
                                  {t('imIntegration.bridge.credentialsHint')}
                                </span>
                                <button
                                  onClick={handleQrAuthStart}
                                  disabled={qrAuthLoading}
                                  className="btn btn-primary gap-1.5 text-[12px]"
                                >
                                  <QrCode size={14} />
                                  {qrAuthLoading ? t('imIntegration.connecting') : t('imIntegration.bridge.authorizeQr')}
                                </button>
                              </div>
                            )}

                            {/* Bridge instance management */}
                            {bridgeInstances.length > 0 ? bridgeInstances.map((inst, idx) => (
                              <div key={idx} className="rounded-xl border border-green-500/20 bg-green-500/5 p-4 space-y-2.5 mt-2">
                                <div className="flex items-center justify-between">
                                  <div className="flex items-center gap-2">
                                    <span className="w-2 h-2 rounded-full bg-green-500" />
                                    <span className="text-[13px] font-semibold text-deepseek-text">{inst.bot_name || platformName('lark_bridge')}</span>
                                  </div>
                                  <span className="text-[10px] text-deepseek-textSecondary bg-deepseek-hover px-2 py-0.5 rounded-full">{inst.version || '-'}</span>
                                </div>
                                <div className="grid grid-cols-2 gap-2 text-[11px] text-deepseek-textSecondary">
                                  <div><span className="opacity-60">{t('imIntegration.bridge.processId')}</span><div className="font-mono text-deepseek-text">{inst.pid || '-'}</div></div>
                                  <div><span className="opacity-60">{t('imIntegration.bridge.appId')}</span><div className="font-mono text-deepseek-text truncate">{inst.app_id || '-'}</div></div>
                                  <div>
                                    <span className="opacity-60">{t('trace.status')}</span>
                                    <div className="flex items-center gap-1">
                                      <span className="w-1.5 h-1.5 rounded-full bg-green-500" />
                                      <span className="text-green-500">{t('sidebar.running')}</span>
                                    </div>
                                  </div>
                                  <div><span className="opacity-60">{t('trace.started')}</span><div className="text-deepseek-text">{inst.started_at ? new Date(inst.started_at).toLocaleString(locale) : '-'}</div></div>
                                </div>
                                <div className="flex gap-2 pt-1">
                                  <button onClick={() => handleBridgeStop(inst)} disabled={bridgeActionLoading}
                                    className="btn btn-secondary gap-1 text-[11px]"
                                  >{bridgeActionLoading ? <Loader2 size={12} className="animate-spin" /> : <Unlink size={12} />}{t('imIntegration.bridge.stop')}</button>
                                  <button onClick={loadBridgeStatus}
                                    className="btn btn-secondary gap-1 text-[11px]"
                                  ><RefreshCw size={12} />{t('customize.refresh')}</button>
                                </div>
                              </div>
                            )) : (
                              <div className="flex flex-col items-center gap-2 py-4 mt-2">
                                <span className="text-[11px] text-deepseek-textSecondary">
                                  {t('imIntegration.bridge.notStarted')}
                                </span>
                                <button onClick={handleBridgeStart} disabled={bridgeActionLoading}
                                  className="btn btn-primary text-[11px]"
                                >{t('imIntegration.bridge.start')}</button>
                              </div>
                            )}
                          </>
                        )}
                      </div>
                    ) : (
                      <>
                        {currentTab === 'config' && renderConfigTab(platform)}
                        {currentTab === 'stats' && renderStatsTab(platform)}
                        {currentTab === 'permissions' && renderPermissionsTab(platform)}
                        {currentTab === 'logs' && renderLogsTab(platform)}
                      </>
                    )}
                  </div>
                </div>
              </div>
            </div>
          );
        })}

        <div className="mt-4 pt-3 border-t border-deepseek-border/50">
          <div className="text-[11px] text-deepseek-textSecondary/60 space-y-1.5">
            <p className="font-medium text-deepseek-textSecondary/80">{t('imIntegration.webhookAddress')}</p>
            <code className="block px-3 py-2 rounded-lg bg-deepseek-bg border border-deepseek-border text-[10px] text-deepseek-textSecondary break-all">
              http://127.0.0.1:{bridgePort}/api/im/webhook/&#123;platform&#125;
            </code>
            <p className="mt-1">{t('imIntegration.webhookHint')}</p>
          </div>
        </div>
      </div>
    </div>
  );
};

export default IMIntegrationPanel;
