import { expect, it } from 'vitest';
import { effortLevels, effectiveEffort } from './effort';

it('uses provider-specific defaults without applying gateway restrictions to custom models', () => {
  const model = { id: 'gateway::mimo-v2.6-pro' };
  expect(effortLevels(model)).toEqual(['off', 'low', 'high', 'max']);
  expect(effectiveEffort(effortLevels(model, 'xhigh'), 'xhigh')).toBe('xhigh');
  expect(effectiveEffort(effortLevels(model, 'minimal'), 'minimal')).toBe('off');
  expect(effortLevels({ ...model, builtinId: 'opencode-go' })).toEqual(['off', 'low', 'medium', 'high']);
  expect(effortLevels({ id: 'opencode-go::deepseek-v4.1-flash' })).toEqual(['low', 'high', 'max']);
  expect(effortLevels({ id: 'openai::gpt-4o' })).toEqual([]);
  expect(effortLevels({ id: 'openai::gpt-4o', reasoning: true })).toContain('high');
});

it('only fills undeclared base levels in partial catalog maps, never explicit maps', () => {
  const model = { id: 'anthropic::claude-fable-5' };
  expect(effortLevels(model)).toEqual(['low', 'medium', 'high', 'xhigh', 'max']);
  expect(effortLevels({ ...model, thinkingLevelMap: { low: null, xhigh: 'high' } })).toEqual(['xhigh']);
  expect(effortLevels({ ...model, reasoning: false, thinkingLevelMap: { low: 'low' } })).toEqual([]);
  expect(effectiveEffort([], 'max')).toBeUndefined();
  expect(effectiveEffort(['low', 'high'], 'medium')).toBe('low');
  expect(effectiveEffort(['minimal', 'high'], 'off')).toBe('minimal');
});
