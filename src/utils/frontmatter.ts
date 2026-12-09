/** Removes a leading YAML frontmatter block (between two `---` lines) so a
 * Markdown preview does not render it as a heading. Text without a closed
 * block is returned unchanged. */
export function stripFrontmatter(text: string): string {
  const match = text.match(/^﻿?---[ \t]*\r?\n[\s\S]*?\r?\n---[ \t]*(?:\r?\n|$)/);
  return match ? text.slice(match[0].length).replace(/^\s*\n/, '') : text;
}
