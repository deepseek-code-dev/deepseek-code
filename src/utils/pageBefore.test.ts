import { describe, expect, it } from 'vitest';
import { pageBefore } from './pageBefore';

describe('pageBefore', () => {
  it('leaves a page however many of its views were opened', () => {
    const visited = ['/', '/chat/1', '/settings', '/settings?tab=models'];
    expect(pageBefore(visited, 3)).toBe(1);
    expect(pageBefore(visited, 1)).toBe(0);
  });

  it('finds nothing before the first page', () => {
    expect(pageBefore(['/settings', '/settings?tab=models'], 1)).toBe(-1);
  });
});
