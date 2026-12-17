// Refresh the built-in OpenCode Go (`opencode-go`) or OpenCode Zen (`opencode`)
// catalog entry from OpenCode's model list. The API key is read from the
// environment and never written to a file.
//
//   OPENCODE_API_KEY=... node scripts/sync-opencode-catalog.mjs go|zen
import fs from 'node:fs';

const key = process.env.OPENCODE_API_KEY;
if (!key) throw new Error('Set OPENCODE_API_KEY to list the OpenCode models');
const SERVICES = {
  go: { id: 'opencode-go', name: 'OpenCode Go', url: 'https://opencode.ai/inference/go/openai/v1/models' },
  zen: { id: 'opencode', name: 'OpenCode Zen', url: 'https://opencode.ai/inference/openai/v1/models' },
};
const service = SERVICES[process.argv[2]];
if (!service) throw new Error('Choose the service to sync: go or zen');

const MODELS_URL = service.url;
const CATALOG = 'src/data/providerCatalog.json';
const PROVIDER_ID = service.id;
// The first entry is the default model of the preset.
const DEFAULT_MODEL = 'deepseek-v4.1-flash';

// OpenCode's transport name -> the protocol name used by the catalog.
const PROTOCOLS = {
  'chat-completions': 'openai-completions',
  responses: 'openai-responses',
  messages: 'anthropic-messages',
  'generate-content': 'google-generative-ai',
};
const EFFORT_LEVELS = ['off', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'];

function inputTypes(model) {
  const inputs = model.modalities?.input || ['text'];
  const types = [];
  if (inputs.includes('text')) types.push('text');
  if (inputs.some(type => type.startsWith('image'))) types.push('image');
  return types.length ? types : ['text'];
}

function thinkingLevelMap(model) {
  const effort = model.capabilities?.reasoning?.effort;
  if (!Array.isArray(effort) || effort.length === 0) return undefined;
  return Object.fromEntries(
    EFFORT_LEVELS.map(level => [level, effort.includes(level) ? level : null]),
  );
}

function compatFor(id, family, api) {
  if (api === 'openai-completions') {
    const compat = { supportsStore: false, supportsDeveloperRole: false, maxTokensField: 'max_tokens' };
    if (id.startsWith('deepseek') || (family || '').startsWith('deepseek')) {
      compat.requiresReasoningContentOnAssistantMessages = true;
      compat.thinkingFormat = 'deepseek';
    }
    return compat;
  }
  if (api === 'openai-responses') return { sessionAffinityFormat: 'openai-nosession' };
  return undefined;
}

// Image, video, speech and embedding models have no conversation transport.
// Zen serves its free chat models only to the OpenCode client (opencode.ai/docs/zen).
const isFree = ({ cost }) => cost?.text?.input?.price === 0 && cost?.text?.output?.price === 0;
const usable = model => service.id !== 'opencode' || !isFree(model);
const transportOf = model => Object.entries(model.api || {}).find(([name]) => PROTOCOLS[name]);

function convert(model, previous) {
  const entry = transportOf(model);
  const [transport, api] = entry;
  const converted = {
    id: model.id,
    name: model.name || model.id,
    enabled: true,
    contextWindow: model.limit?.context,
    maxTokens: model.limit?.output,
    inputTypes: inputTypes(model),
    api: PROTOCOLS[transport],
    reasoning: model.capabilities?.reasoning?.supported === true,
    baseUrl: api.base_url,
  };
  // Keep a deliberately lower context limit (GPT-6 Astra 256K, GPT-5.4 272K).
  if (previous?.contextWindow < converted.contextWindow) converted.contextWindow = previous.contextWindow;
  if (converted.contextWindow == null) delete converted.contextWindow;
  if (converted.maxTokens == null) delete converted.maxTokens;
  const levels = thinkingLevelMap(model);
  if (levels) converted.thinkingLevelMap = levels;
  // Compat describes one transport; regenerate it when the upstream protocol changed.
  const compat = previous?.api === converted.api && previous.compat
    ? previous.compat
    : compatFor(model.id, model.family, converted.api);
  if (compat) converted.compat = compat;
  return converted;
}

const response = await fetch(MODELS_URL, {
  headers: { authorization: `Bearer ${key}`, 'x-opencode-session': `catalog-sync-${Date.now()}` },
});
if (!response.ok) {
  throw new Error(`OpenCode answered ${response.status} ${response.statusText}: ${(await response.text()).slice(0, 200)}`);
}
const payload = await response.json();
if (!Array.isArray(payload.data) || payload.data.length === 0) {
  throw new Error('OpenCode returned no models');
}

const catalog = JSON.parse(fs.readFileSync(CATALOG, 'utf8'));
const index = catalog.providers.findIndex(provider => provider.id === PROVIDER_ID);
const previous = index === -1 ? null : catalog.providers[index];
const previousModels = new Map((previous?.models || []).map(model => [model.id, model]));
const models = payload.data
  .filter(model => usable(model) && transportOf(model))
  .map(model => convert(model, previousModels.get(model.id)))
  .sort((a, b) => (b.id === DEFAULT_MODEL) - (a.id === DEFAULT_MODEL));
const diff = models.filter(model => {
  const before = previousModels.get(model.id);
  return !before || JSON.stringify(before) !== JSON.stringify(model);
});
const entry = { id: PROVIDER_ID, name: service.name, baseUrl: '', models };
if (index === -1) {
  const zen = catalog.providers.findIndex(provider => provider.id === 'opencode');
  catalog.providers.splice(zen === -1 ? catalog.providers.length : zen, 0, entry);
} else {
  catalog.providers[index] = entry;
}
fs.writeFileSync(CATALOG, `${JSON.stringify(catalog, null, 2)}\n`, 'utf8');
console.log(`${index === -1 ? 'Added' : 'Updated'} ${PROVIDER_ID}: ${models.length} models (${diff.length} changed)`);
