import { describe, expect, it } from 'vitest';
import base from '../../src-tauri/tauri.conf.json';
import linux from '../../src-tauri/tauri.linux.conf.json';
import windows from '../../src-tauri/tauri.windows.conf.json';

// The Windows and Linux files replace the whole window entry, so each has to carry this.
describe.each([['macOS', base], ['Linux', linux], ['Windows', windows]])('main window on %s', (_name, config) => {
  const [main] = config.app.windows;

  it('shrinks to the free part of a small screen', () => {
    expect(main.preventOverflow).toBe(true);
    expect(main.minHeight).toBeLessThanOrEqual(480);
    expect(main.minWidth).toBeLessThanOrEqual(800);
  });
});

// Tauri does not count a Linux title bar when it fits the window to the
// screen, and the app draws its own controls (hasCustomTitleBar).
it.each([['Linux', linux], ['Windows', windows]])('has no system title bar on %s', (_name, config) => {
  expect(config.app.windows[0].decorations).toBe(false);
});
