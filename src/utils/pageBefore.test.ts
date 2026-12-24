import { describe, expect, it } from 'vitest';
import { pageBefore, settingsParent } from './pageBefore';

describe('pageBefore', () => {
  it('leaves a page however many of its views were opened', () => {
    const visited = ['/', '/chat/1', '/settings', '/settings?tab=models'];
    expect(pageBefore(visited, 3)).toBe(1);
    expect(pageBefore(visited, 1)).toBe(0);
  });

  it('climbs the settings one level at a time', () => {
    expect(settingsParent('/settings', '?tab=providers&provider=a')).toBe('/settings?tab=providers');
    expect(settingsParent('/settings', '?tab=providers')).toBe('/settings');
    expect(settingsParent('/settings', '')).toBeNull();
    expect(settingsParent('/settings', '?tab=customize&section=skills&item=a')).toBe('/settings?tab=customize&section=skills');
    expect(settingsParent('/settings', '?tab=customize&section=skills')).toBe('/settings?tab=customize');
    expect(settingsParent('/customize', '?section=mcp')).toBe('/customize');
    expect(settingsParent('/customize', '')).toBeNull();
    expect(settingsParent('/memory', '?tab=x')).toBeNull();
  });

  it('finds nothing before the first page', () => {
    expect(pageBefore(['/settings', '/settings?tab=models'], 1)).toBe(-1);
  });
});
