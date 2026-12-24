import { describe, expect, it } from 'vitest';
import base from '../../src-tauri/tauri.conf.json';
import windows from '../../src-tauri/tauri.windows.conf.json';

// The Windows file replaces the whole window entry, so both have to carry this.
describe.each([['Linux and macOS', base], ['Windows', windows]])('main window on %s', (_name, config) => {
  const [main] = config.app.windows;

  it('shrinks to the free part of a small screen', () => {
    expect(main.preventOverflow).toBeTruthy();
    expect(main.minHeight).toBeLessThanOrEqual(480);
    expect(main.minWidth).toBeLessThanOrEqual(800);
  });
});

it('leaves room for the Linux title bar, which Tauri does not count', () => {
  expect(base.app.windows[0].preventOverflow.height).toBeGreaterThanOrEqual(68);
});
