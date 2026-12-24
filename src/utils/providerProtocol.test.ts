import { describe, expect, it } from 'vitest';
import { addressForApi, protocolName } from './providerProtocol';

describe('provider protocol', () => {
  it('moves only official addresses to the chosen API', () => {
    expect(addressForApi('', 'anthropic-messages')).toBe('https://api.anthropic.com');
    expect(addressForApi('https://api.openai.com/v1/', 'google-generative-ai')).toBe('https://generativelanguage.googleapis.com/v1beta');
    expect(addressForApi('https://api.deepseek.com', 'anthropic-messages')).toBe('https://api.deepseek.com/anthropic');
    expect(addressForApi('https://api.deepseek.com/anthropic', 'openai-responses')).toBe('https://api.deepseek.com');
    for (const own of ['https://gateway.example/v1', 'https://api.deepseek.com.example/v1']) {
      expect(addressForApi(own, 'anthropic-messages')).toBe(own);
    }
  });

  it('names an API like the CLI does', () => {
    expect(['openai-codex-responses', 'mistral-conversations', 'google-vertex'].map(protocolName)).toEqual(['OpenAI Responses', 'OpenAI', 'Gemini']);
  });
});
