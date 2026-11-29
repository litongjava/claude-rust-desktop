import type { RequestSnapshot } from '../trajectory/model';

const number = (value: unknown): number | null => typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : null;
export const formatTokens = (value: number) => value >= 1_000_000 ? `${+(value / 1_000_000).toFixed(1)}M` : value >= 1_000 ? `${+(value / 1_000).toFixed(1)}k` : Math.round(value).toLocaleString();
export const formatDuration = (ms: number | null) => ms == null ? 'Unavailable' : `${(ms / 1000).toFixed(1)}s`;

/** Snapshots are cumulative within a request. Count the latest version once. */
export function sessionRequests(messages: any[], includeRecorded = false): RequestSnapshot[] {
  const requests = new Map<string, RequestSnapshot>();
  for (const message of messages) {
    if (includeRecorded) {
      for (const row of message.recordedUsage ?? []) requests.set(row.id, row);
    }
    for (const request of message.requestSnapshots ?? []) {
      if (!request.id) continue;
      const saved = requests.get(request.id);
      requests.set(request.id, { ...saved, ...request, originSession: saved?.originSession ?? request.originSession });
    }
  }
  return [...requests.values()];
}

export function requestUsage(request: RequestSnapshot) {
  const usage = request.normalizedUsage;
  const uncachedInput = usage?.input_uncached ?? 0;
  const cachedInput = usage?.cache_read ?? 0;
  const cacheWrite = usage?.cache_write ?? 0;
  const output = usage?.output ?? 0;
  const totalInput = request.inputTokens ?? 0;
  return { uncachedInput, cachedInput, cacheWrite, output, totalInput,
    total: request.totalTokens ?? 0,
    available: Object.values(usage ?? {}).some(n => n != null),
    cacheReported: usage?.cache_read != null };
}

function ownedRequests(messages: any[], includeRecorded: boolean) {
  return sessionRequests(messages, includeRecorded).filter(request => !request.originSession);
}

/** The engine supplies the prefix total for each message and its own charges separately. */
export function aggregateUsage(messages: any[], scope: 'session' | 'message' = 'session') {
  const requests = ownedRequests(messages, true);
  const saved = [...messages].reverse().find(message => message.usageTotals)?.usageTotals[scope];
  // A standalone response preview can also display the request measurement directly.
  const single = requests.length === 1 ? requests[0] : undefined;
  const counts = saved ?? single?.normalizedUsage;
  const empty = (saved?.requests ?? requests.length) === 0;
  const count = (value: unknown) => number(value) ?? (empty ? 0 : null);
  const input = count(saved ? saved.input_including_cache : single?.inputTokens);
  const total = count(saved ? saved.total : single?.totalTokens);
  const measuredRequests: number = saved?.measured_requests ?? Number(single != null && requestUsage(single).available);
  const cachedInput = count(counts?.cache_read);
  return { requests, total, totalInput: input, uncachedInput: count(counts?.input_uncached),
    cachedInput, cacheWrite: count(counts?.cache_write), output: count(counts?.output), measuredRequests,
    available: empty || measuredRequests > 0,
    cacheReported: measuredRequests > 0 && counts?.cache_read != null,
    cacheHit: cachedInput != null && input != null && input > 0 ? cachedInput / input * 100 : null };
}

export function sessionStatistics(messages: any[]) {
  const requests = ownedRequests(messages, false);
  const durations = requests.map(r => number(r.totalDurationMs) ?? (r.endedAt != null ? number(r.endedAt - r.startedAt) : null)).filter((v): v is number => v != null);
  const ttfts = requests.map(r => number(r.ttftMs)).filter((v): v is number => v != null);
  const generated = requests.filter(r => number(r.normalizedUsage?.output) != null && (number(r.generationMs) ?? 0) > 0);
  const generationMs = generated.reduce((sum, r) => sum + r.generationMs!, 0);
  // Merge overlapping tool intervals so parallel tools do not inflate wall time.
  const intervals: [number, number][] = messages.flatMap(m => (m.toolCalls || []).flatMap((tool: any) =>
    number(tool.startedAt) != null && number(tool.endedAt) != null && tool.endedAt >= tool.startedAt ? [[tool.startedAt, tool.endedAt]] : []));
  intervals.sort((a, b) => a[0] - b[0]);
  let end = 0, toolMs = 0;
  for (const [start, stop] of intervals) { toolMs += Math.max(0, stop - Math.max(start, end)); end = Math.max(end, stop); }
  return { turns: messages.filter(m => m.role === 'user').length, steps: requests.length,
    llmMs: durations.length ? durations.reduce((a, b) => a + b, 0) : null,
    toolMs: intervals.length ? toolMs : messages.some(m => m.toolCalls?.length) ? null : 0,
    ttftMs: ttfts.length ? ttfts.reduce((a, b) => a + b, 0) / ttfts.length : null,
    tps: generationMs ? generated.reduce((sum, r) => sum + (r.normalizedUsage?.output ?? 0), 0) * 1000 / generationMs : null };
}

/** Character-based estimates are explicitly labeled; never claim tokenizer precision. */
export function estimateTokens(value: unknown): number {
  const text = typeof value === 'string' ? value : JSON.stringify(value ?? '') || '';
  const cjk = (text.match(/[\u3400-\u9fff]/g) || []).length;
  return Math.ceil((text.length - cjk) / 4 + cjk);
}
export function contextBreakdown(messages: any[], limit?: number | null) {
  // Search has its own short prompt; it contributes usage but cannot replace
  // the main conversation's active context, model capacity or completion reserve.
  const requests = sessionRequests(messages).filter(request => request.source !== 'web_search');
  const latest = requests[requests.length - 1];
  const tools = (latest?.tools || []).map(tool => ({ name: tool.name, tokens: estimateTokens(tool), mcp: /^mcp(?:_|__|\.)/i.test(tool.name), description: tool.description }));
  const system = [latest?.systemPrompt, ...(latest?.systemMessages || []).map(m => typeof m.content === 'string' ? m.content : JSON.stringify(m.content))].filter(Boolean).join('\n');
  const skills = [...system.matchAll(/<(?:available_skills|skills|skill_instructions)\b[^>]*>[\s\S]*?<\/(?:available_skills|skills|skill_instructions)>/gi)].map(match => match[0]).join('\n');
  const skillTokens = estimateTokens(skills);
  const systemTokens = Math.max(0, estimateTokens(system) - skillTokens);
  const toolTokens = tools.reduce((sum, tool) => sum + tool.tokens, 0);
  const reported = latest ? requestUsage(latest) : null;
  const knownInput = latest?.inputTokens != null;
  // The latest completed request reflects active context even after compaction;
  // session token totals must never be used as a context size.
  const used = knownInput ? reported!.total : systemTokens + skillTokens + toolTokens + messages.reduce((sum, m) => sum + estimateTokens(m.content) + estimateTokens(m.thinking || '') + (m.toolCalls?.length ? estimateTokens(m.toolCalls) : 0), 0);
  const fixed = systemTokens + skillTokens + toolTokens;
  const scale = fixed > used && fixed > 0 ? used / fixed : 1;
  const mcp = Math.floor(tools.filter(t => t.mcp).reduce((sum, t) => sum + t.tokens, 0) * scale);
  const builtin = Math.floor(tools.filter(t => !t.mcp).reduce((sum, t) => sum + t.tokens, 0) * scale);
  const prompt = Math.floor(systemTokens * scale), skill = Math.floor(skillTokens * scale);
  const window = number(limit) ?? number(latest?.contextWindow);
  const capacity = window != null && window > 0 ? window : null;
  const rows = [
    { label: 'Messages', tokens: Math.max(0, used - mcp - builtin - prompt - skill), color: '#2f7de1' },
    { label: 'MCP tools', tokens: mcp, color: '#fa653c' },
    { label: 'System tools', tokens: builtin, color: '#14b887' },
    { label: 'System prompt', tokens: prompt, color: '#e9a700' },
    { label: 'Skills', tokens: skill, color: '#e679a8' },
  ];
  // Native context compression reserves two maximum completions.
  const buffer = number(latest?.reservedForCompletion) ?? (number(latest?.maxOutputTokens) == null ? null : latest!.maxOutputTokens! * 2);
  return { rows, tools, used, buffer, limit: capacity, free: capacity == null ? null : Math.max(0, capacity - used - (buffer || 0)),
    percent: capacity == null ? null : used / capacity * 100, estimated: !knownInput, latest, system };
}
