// Regenerate src/data/opencodeModels.json, the stored OpenCode model values that
// fill missing context_window / max_tokens / vision settings at runtime.
// The API key is read from the environment and never written to a file.
//
//   OPENCODE_API_KEY=... node scripts/sync-opencode-models.mjs
import fs from 'node:fs';

const key = process.env.OPENCODE_API_KEY;
const MODELS_URL = 'https://opencode.ai/inference/v1/models';
const GO_MODELS_URL = 'https://opencode.ai/inference/go/openai/v1/models';
const OUTPUT = 'src/data/opencodeModels.json';

async function list(url, auth) {
  const headers = { 'x-opencode-session': `catalog-sync-${Date.now()}` };
  if (auth && key) headers.authorization = `Bearer ${key}`;
  const response = await fetch(url, { headers });
  if (!response.ok) {
    throw new Error(`${url} answered ${response.status} ${response.statusText}: ${(await response.text()).slice(0, 200)}`);
  }
  const payload = await response.json();
  if (!Array.isArray(payload.data) || payload.data.length === 0) {
    throw new Error(`${url} returned no models`);
  }
  return payload.data;
}

const positive = value => (typeof value === 'number' && value > 0 ? value : null);

function price(model, kind) {
  try {
    const text = model.cost.text;
    if (kind === 'output') return positive(text.output.price);
    if (kind === 'cache') return positive(text.input.cache.read);
    return positive(text.input.price);
  } catch {
    return null;
  }
}

const ORDER = ['text', 'image', 'video', 'audio', 'pdf'];
function inputTypes(model) {
  const kinds = new Set();
  for (const value of model.modalities?.input || []) {
    if (value === 'text') kinds.add('text');
    else if (value.startsWith('image/')) kinds.add('image');
    else if (value.startsWith('video/')) kinds.add('video');
    else if (value.startsWith('audio/') || value === 'audio') kinds.add('audio');
    else if (value === 'application/pdf') kinds.add('pdf');
  }
  return ORDER.filter(kind => kinds.has(kind));
}

const supported = entry => entry?.supported === true;

const full = await list(MODELS_URL, false);
const go = await list(GO_MODELS_URL, true);
const fullById = new Map(full.map(model => [model.id, model]));
const goById = new Map(go.map(model => [model.id, model]));

const models = [...new Set([...fullById.keys(), ...goById.keys()])].sort().map(id => {
  const model = fullById.get(id) || goById.get(id);
  const limit = model.limit || {};
  const types = inputTypes(model);
  const input = price(model, 'input');
  const output = price(model, 'output');
  const cache = price(model, 'cache');
  return {
    id,
    name: model.name || id,
    type: model.type ?? null,
    canonicalId: model.canonical_id ?? null,
    contextWindow: positive(limit.context),
    inputTokens: positive(limit.input),
    outputTokens: positive(limit.output),
    costPer1kInput: input === null ? null : input / 1000,
    costPer1kOutput: output === null ? null : output / 1000,
    cacheReadPer1k: cache === null ? null : cache / 1000,
    inputTypes: types,
    supportsVision: types.includes('image'),
    supportsTools: supported(model.capabilities?.tools),
    reasoning: supported(model.capabilities?.reasoning),
    api: model.recommended_api ?? Object.keys(model.api || {})[0] ?? null,
    go: goById.has(id),
  };
});

const document = {
  source: MODELS_URL,
  goSource: GO_MODELS_URL,
  fetchedAt: new Date().toISOString().slice(0, 10),
  costUnit: 'USD per 1k tokens (converted from the catalogue per-million prices)',
  inputTypesNote: 'normalized from modalities.input; supportsVision is the image entry of inputTypes',
  modelCount: models.length,
  models,
};
fs.writeFileSync(OUTPUT, `${JSON.stringify(document, null, 2)}\n`, 'utf8');
console.log(`Wrote ${OUTPUT}: ${models.length} models (${models.filter(model => model.go).length} from the Go endpoint)`);
