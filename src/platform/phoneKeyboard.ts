/** Less than this much missing height is browser chrome, not a keyboard. */
const KEYBOARD_MIN_HEIGHT = 120;

/**
 * Keeps the page still while an on-screen keyboard is open. iOS leaves the page
 * as tall as the screen and slides it up to show the focused field, which takes
 * the title bar away. Instead the page shrinks to the part above the keyboard and
 * its own content scrolls. `--app-height` and `data-keyboard` are used in index.css.
 */
export function followPhoneKeyboard(): () => void {
  const viewport = window.visualViewport;
  if (!viewport || !window.matchMedia?.('(pointer: coarse)').matches) return () => {};
  const root = document.documentElement;
  let height = 0;
  const update = () => {
    // Zooming shrinks the visual viewport too.
    const visible = Math.round(viewport.height * viewport.scale);
    const open = root.clientHeight - visible > KEYBOARD_MIN_HEIGHT;
    if (!open) {
      height = 0;
      root.removeAttribute('data-keyboard');
      root.style.removeProperty('--app-height');
      return;
    }
    if (viewport.scale < 1.01 && (window.scrollY || viewport.offsetTop)) window.scrollTo(0, 0);
    if (visible === height) return;
    height = visible;
    root.setAttribute('data-keyboard', '');
    root.style.setProperty('--app-height', `${visible}px`);
    // The composer's buttons are below its text.
    const field = document.activeElement;
    (field?.closest('[data-composer]') ?? field)?.scrollIntoView?.({ block: 'nearest' });
  };
  viewport.addEventListener('resize', update);
  viewport.addEventListener('scroll', update);
  update();
  return () => {
    viewport.removeEventListener('resize', update);
    viewport.removeEventListener('scroll', update);
  };
}
