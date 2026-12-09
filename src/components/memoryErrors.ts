type Translate = (key: string, params?: Record<string, string | number>) => string;

const reasons: [RegExp, (match: RegExpMatchArray, t: Translate) => string][] = [
  [/^missing\/nonempty (## .+) section$/, (m, t) => t('memoryPage.reasonSection', { heading: m[1] })],
  [/^missing\/string field: (.+)$/, (m, t) => t('memoryPage.reasonField', { field: m[1] })],
  [/^missing metadata$/, (_, t) => t('memoryPage.reasonField', { field: 'metadata' })],
  [/^empty memory body$/, (_, t) => t('memoryPage.reasonEmptyBody')],
  [/^(missing|unterminated) frontmatter$/, (_, t) => t('memoryPage.reasonFrontmatter')],
  [/^(invalid frontmatter YAML|frontmatter must be a mapping|invalid or duplicate YAML fields)$/, (_, t) => t('memoryPage.reasonYaml')],
  [/^invalid metadata\.type$/, (_, t) => t('memoryPage.reasonType')],
  [/^credential-like content is not active memory$/, (_, t) => t('memoryPage.reasonCredential')],
  [/^memory exceeds 64 KiB$/, (_, t) => t('memoryPage.reasonTooLarge')],
  [/^description exceeds 512 UTF-8 bytes$/, (_, t) => t('memoryPage.reasonDescription')],
];

/** Turns a memory save error into text for the user. Only a real version
 * conflict suggests refreshing; format errors say what to fix. */
export function memoryErrorText(error: unknown, t: Translate): string {
  const message = String(error instanceof Error ? error.message : error);
  if (message.startsWith('Memory changed since read:')) return t('memoryPage.conflict', { message });
  const invalid = message.match(/^Invalid memory: (.+)$/);
  if (invalid) {
    for (const [pattern, text] of reasons) {
      const match = invalid[1].match(pattern);
      if (match) return t('memoryPage.invalidFormat', { reason: text(match, t) });
    }
    return t('memoryPage.invalidFormat', { reason: invalid[1] });
  }
  return t('memoryPage.saveFailed', { message });
}
