import { expect, it } from 'vitest';
import { stripFrontmatter } from './frontmatter';

it('drops a leading frontmatter block and keeps the body', () => {
  expect(stripFrontmatter('---\nname: a\ndescription: "b"\n---\n\n# Title\nBody')).toBe('# Title\nBody');
  expect(stripFrontmatter('---\r\nname: a\r\n---\r\nBody')).toBe('Body');
});

it('leaves text without a closed leading block unchanged', () => {
  expect(stripFrontmatter('# Title\n---\nname: a\n---')).toBe('# Title\n---\nname: a\n---');
  expect(stripFrontmatter('---\nname: a\nBody')).toBe('---\nname: a\nBody');
});
