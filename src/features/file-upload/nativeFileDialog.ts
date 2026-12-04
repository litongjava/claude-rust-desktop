import { hasNativeDesktop } from '../../services/bridgeConnection';

const NATIVE_FILE_FILTERS = [
  {
    name: 'Supported Files',
    extensions: [
      'png', 'jpg', 'jpeg', 'gif', 'webp',
      'pdf', 'txt', 'md', 'csv', 'json', 'xml', 'yaml', 'yml',
      'js', 'jsx', 'ts', 'tsx', 'py', 'java', 'cpp', 'c', 'h', 'cs', 'go', 'rs',
      'rb', 'php', 'swift', 'kt', 'scala', 'html', 'css', 'scss', 'less', 'sql',
      'sh', 'bash', 'vue', 'svelte', 'lua', 'r', 'm', 'pl', 'ex', 'exs',
      'docx', 'xlsx', 'pptx', 'odt', 'rtf', 'epub',
      'mp4', 'webm', 'mov', 'avi', 'mp3', 'wav', 'ogg', 'm4a',
    ],
  },
  { name: 'PDF Documents', extensions: ['pdf'] },
  { name: 'Images', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp'] },
];

export function isNativeDesktopFileDialogAvailable(): boolean {
  return hasNativeDesktop();
}

/**
 * Opens the OS native multi-file selector via `@tauri-apps/plugin-dialog`.
 * Returns absolute local paths, or `null` when cancelled.
 */
export async function pickNativeDesktopFiles(): Promise<string[] | null> {
  if (!isNativeDesktopFileDialogAvailable()) {
    return null;
  }
  const { open } = await import('@tauri-apps/plugin-dialog');
  const selected = await open({
    multiple: true,
    directory: false,
    filters: NATIVE_FILE_FILTERS,
  });
  if (!selected) {
    return null;
  }
  const list = Array.isArray(selected) ? selected : [selected];
  const paths = list.filter((item): item is string => typeof item === 'string' && item.trim().length > 0);
  return paths.length > 0 ? paths : null;
}
