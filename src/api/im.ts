import { request } from './client';

export interface ImChannelCapabilities {
  stream_mode: 'none' | 'edit_in_place' | 'card_patch';
  buttons: 'none' | 'native_callback';
  supports_typing: boolean;
  supports_media_send: boolean;
  supports_quote: boolean;
  supports_qr_login: boolean;
  max_text_chars: number;
  max_file_bytes: number;
  reply_window_quota: number | null;
}

export type ImAuthState =
  | { state: 'disconnected'; reason?: string | null }
  | { state: 'connecting' }
  | { state: 'qr_ready'; qr_content: string; qr_svg?: string | null }
  | { state: 'qr_scanned' }
  | { state: 'verify_code_required' }
  | { state: 'connected'; account_id: string; display_name?: string | null }
  | { state: 'token_expired'; account_id: string; message: string }
  | { state: 'error'; message: string };

export interface ImChannelStatus {
  channel_id: string;
  display_name: string;
  connected: boolean;
  state: ImAuthState;
  capabilities: ImChannelCapabilities;
  active_account_id?: string | null;
}

export interface ImLoginResponse {
  status: string;
  channel_id: string;
  session_id?: string;
  auth_state?: ImAuthState | null;
  message?: string;
}

export async function listImChannels(): Promise<{ channels: ImChannelStatus[] }> {
  return (await request('/im/channels')).json();
}

export async function startImChannel(channelId: string) {
  return (await request(`/im/channels/${encodeURIComponent(channelId)}/start`, { method: 'POST' })).json();
}

export async function stopImChannel(channelId: string) {
  return (await request(`/im/channels/${encodeURIComponent(channelId)}/stop`, { method: 'POST' })).json();
}

export async function disconnectImChannel(channelId: string) {
  return (await request(`/im/channels/${encodeURIComponent(channelId)}/disconnect`, { method: 'POST' })).json();
}

export async function startImChannelLogin(channelId: string): Promise<ImLoginResponse> {
  return (await request(`/im/channels/${encodeURIComponent(channelId)}/login/start`, { method: 'POST' })).json();
}

export async function getImChannelLoginStatus(channelId: string): Promise<ImLoginResponse> {
  return (await request(`/im/channels/${encodeURIComponent(channelId)}/login/status`)).json();
}

export async function submitImChannelVerifyCode(channelId: string, code: string) {
  return (
    await request(`/im/channels/${encodeURIComponent(channelId)}/login/verify`, {
      method: 'POST',
      body: JSON.stringify({ code }),
    })
  ).json();
}

export async function cancelImChannelLogin(channelId: string) {
  return (await request(`/im/channels/${encodeURIComponent(channelId)}/login/cancel`, { method: 'POST' })).json();
}
