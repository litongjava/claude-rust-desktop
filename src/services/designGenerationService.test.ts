import { beforeEach, describe, expect, it, vi } from 'vitest';

const request = vi.hoisted(() => vi.fn());
vi.mock('../api/client', () => ({ request }));

import { generateDesignCode } from './designGenerationService';

const reply = (text: string) => ({ json: async () => ({ text }) });

describe('generateDesignCode', () => {
  beforeEach(() => request.mockClear());

  it('asks the tool-free design route with the selected provider and model', async () => {
    request.mockResolvedValue(reply('```html\n<!DOCTYPE html><html><body>Timer</body></html>\n```'));
    const result = await generateDesignCode('A timer', 'prototype', undefined, 'cli::deepseek-chat');
    expect(request).toHaveBeenCalledWith('/design/generate', expect.objectContaining({ method: 'POST' }));
    const body = JSON.parse(request.mock.calls[0][1].body);
    expect(body).toMatchObject({ model: 'deepseek-chat', provider_id: 'cli', prompt: 'A timer' });
    expect(body.system).toContain('HTML');
    expect(result.success).toBe(true);
    expect(result.htmlCode).toContain('Timer');
  });

  it('reports a reply without HTML distinctly', async () => {
    request.mockResolvedValue(reply('I wrote index.html for you.'));
    expect(await generateDesignCode('A timer', 'prototype', undefined, 'cli::m')).toMatchObject({ success: false, code: 'no_html' });
  });

});
