import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { followPhoneKeyboard } from './phoneKeyboard';

const root = document.documentElement;
let viewport: EventTarget & { height: number; scale: number; offsetTop: number };
let stop = () => {};
const show = (height: number, scale = 1, offsetTop = 0) => {
  Object.assign(viewport, { height, scale, offsetTop });
  viewport.dispatchEvent(new Event('resize'));
};

beforeEach(() => {
  viewport = Object.assign(new EventTarget(), { height: 874, scale: 1, offsetTop: 0 });
  vi.stubGlobal('visualViewport', viewport);
  vi.stubGlobal('matchMedia', () => ({ matches: true }));
  vi.stubGlobal('scrollTo', vi.fn());
  Object.defineProperty(root, 'clientHeight', { configurable: true, value: 874 });
  stop = followPhoneKeyboard();
});
afterEach(() => { show(874); stop(); vi.unstubAllGlobals(); delete (root as { clientHeight?: number }).clientHeight; });

describe('phone keyboard', () => {
  it('shrinks the page to the part above the keyboard and restores it', () => {
    show(480, 1, 369);
    expect(root).toHaveAttribute('data-keyboard');
    expect(root.style.getPropertyValue('--app-height')).toBe('480px');
    expect(window.scrollTo).toHaveBeenCalledWith(0, 0);
    show(874);
    expect(root).not.toHaveAttribute('data-keyboard');
    expect(root.style.getPropertyValue('--app-height')).toBe('');
  });

  it('shows the whole composer, not only its text', () => {
    document.body.innerHTML = '<div data-composer><textarea></textarea><button>Send</button></div>';
    const composer = document.querySelector<HTMLElement>('[data-composer]')!;
    composer.scrollIntoView = vi.fn();
    document.querySelector('textarea')!.focus();
    show(480);
    expect(composer.scrollIntoView).toHaveBeenCalledWith({ block: 'nearest' });
    document.body.innerHTML = '';
  });

  it('ignores zooming and browser toolbars', () => {
    show(437, 2);
    expect(root).not.toHaveAttribute('data-keyboard');
    show(800);
    expect(root).not.toHaveAttribute('data-keyboard');
  });
});
