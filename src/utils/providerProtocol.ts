import type { Provider } from '../api';

export function inferApiFromProtocol(protocol?: string, format?: Provider['format']): string {
  if (protocol === 'openai-responses' || protocol === 'openai-codex-responses' || protocol === 'azure-openai-responses') return 'openai-responses';
  if (protocol === 'openai-completions' || protocol === 'mistral-conversations') return 'openai-completions';
  if (protocol === 'anthropic-messages') return 'anthropic-messages';
  if (protocol === 'google-generative-ai' || protocol === 'google-vertex') return 'google-generative-ai';
  if (format === 'anthropic') return 'anthropic-messages';
  if (format === 'gemini') return 'google-generative-ai';
  return 'openai-completions';
}

/** Every model names its own protocol; one that names none uses the provider's. */
export function protocolsInUse(p: Provider): string[] {
  const used = [...new Set(p.models.map(m => m.api || p.protocol).filter((api): api is string => !!api))];
  return used.length || !p.protocol ? used : [p.protocol];
}

const API_NAMES: Record<string, string> = {
  'openai-responses': 'OpenAI Responses', 'openai-completions': 'OpenAI',
  'anthropic-messages': 'Anthropic', 'google-generative-ai': 'Gemini', 'bedrock-converse-stream': 'Bedrock',
};
/** Short name of a protocol's API, as the CLI's /provider panel shows it. */
export function protocolName(protocol: string): string {
  return API_NAMES[protocol] ?? API_NAMES[inferApiFromProtocol(protocol)];
}

const DEFAULT_URLS: Record<string, string> = {
  'openai-responses': 'https://api.openai.com/v1', 'openai-completions': 'https://api.openai.com/v1',
  'anthropic-messages': 'https://api.anthropic.com', 'google-generative-ai': 'https://generativelanguage.googleapis.com/v1beta',
};
/** The address after switching to an API. Only official addresses move; a gateway's stays as typed. */
export function addressForApi(address: string, api: string): string {
  const current = address.trim().replace(/\/+$/, '');
  if (!current || Object.values(DEFAULT_URLS).includes(current)) return DEFAULT_URLS[api] ?? address;
  if (/^https:\/\/api\.deepseek\.com(\/v1|\/anthropic)?$/.test(current)) {
    return api === 'anthropic-messages' ? 'https://api.deepseek.com/anthropic' : current.replace(/\/anthropic$/, '');
  }
  return address;
}

export function addressHost(address: string): string {
  try { return new URL(address).host; } catch { return address; }
}
