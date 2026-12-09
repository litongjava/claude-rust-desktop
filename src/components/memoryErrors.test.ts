import { expect, it } from 'vitest';
import { translate } from '../locales';
import { memoryErrorText } from './memoryErrors';

const zh = (key: string, params?: Record<string, string | number>) => translate('zh', key, params);

it('explains format errors without suggesting a refresh', () => {
  const text = memoryErrorText(new Error('Invalid memory: missing/nonempty ## Why section'), zh);
  expect(text).toBe('记忆格式不正确：feedback 和 project 类型的记忆需要非空的 ## Why 小节');
  expect(text).not.toContain('刷新');
  expect(memoryErrorText(new Error('Invalid memory: missing/string field: name'), zh)).toContain('name 字段');
  expect(memoryErrorText(new Error('Invalid memory: index outside scope'), zh)).toBe('记忆格式不正确：index outside scope');
});

it('suggests refreshing only for a real conflict', () => {
  expect(memoryErrorText(new Error('Memory changed since read: a.md'), zh)).toContain('刷新');
  expect(memoryErrorText(new Error('Memory store is busy'), zh)).toBe('保存失败：Memory store is busy');
});
