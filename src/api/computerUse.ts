import { request } from './client';

export type ComputerUsePermissionKind = 'accessibility' | 'screen_recording';

export interface ComputerUseDiagnostics {
  platform: string;
  accessibility_trusted?: boolean;
  screen_recording_granted?: boolean;
  screen_locked?: boolean;
  visible_window_count?: number;
  ready: boolean;
  hints: string[];
}

export interface RequestPermissionResponse {
  platform: string;
  kind: string;
  opened: boolean;
  diagnostics: ComputerUseDiagnostics;
}

export const computerUseApi = {
  diagnostics: async (): Promise<ComputerUseDiagnostics> =>
    (await request('/computer-use/diagnostics')).json(),

  requestPermission: async (
    kind: ComputerUsePermissionKind,
  ): Promise<RequestPermissionResponse> =>
    (
      await request('/computer-use/request-permission', {
        method: 'POST',
        body: JSON.stringify({ kind }),
      })
    ).json(),
};
