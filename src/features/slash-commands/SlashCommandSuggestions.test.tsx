import { render, screen, fireEvent } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { renderHook, act } from '@testing-library/react';
import SlashCommandSuggestions from './SlashCommandSuggestions';
import { slashItems, useSlashMenu } from './useSlashMenu';

const commands = Array.from({ length: 20 }, (_, index) => ({
  name: `/command${index}`,
  description: `Command ${index}`,
  kind: 'command' as const,
}));

function fixture(top: number, bottom: number) {
  const anchor = document.createElement('div');
  const boundary = document.createElement('div');
  anchor.getBoundingClientRect = () => ({ top, bottom, left: 20, width: 500 }) as DOMRect;
  boundary.getBoundingClientRect = () => ({ top: 0, bottom: 800 }) as DOMRect;
  return { anchorRef: { current: anchor }, boundaryRef: { current: boundary }, index: 0, onHover: vi.fn(), onSelect: vi.fn() };
}

afterEach(() => vi.restoreAllMocks());

describe('SlashCommandSuggestions positioning', () => {
  it('keeps the menu below the composer while filtering and restoring results', () => {
    vi.spyOn(window, 'innerHeight', 'get').mockReturnValue(800);
    // A short result fits above, but the full menu only fits below.
    vi.spyOn(HTMLElement.prototype, 'scrollHeight', 'get').mockImplementation(function (this: HTMLElement) {
      return this.children.length * 40;
    });
    const props = fixture(220, 320);
    const { rerender } = render(<SlashCommandSuggestions {...props} items={commands} />);
    const menu = screen.getByLabelText('Slash commands');
    expect(menu.style.top).toBe('324px');
    rerender(<SlashCommandSuggestions {...props} items={commands.slice(0, 1)} />);
    fireEvent.resize(window);
    expect(menu.style.top).toBe('324px');
    expect(menu.style.bottom).toBe('');
    rerender(<SlashCommandSuggestions {...props} items={commands} />);
    expect(menu.style.top).toBe('324px');
  });

  it('anchors the bottom edge above the composer and still selects filtered commands', () => {
    vi.spyOn(window, 'innerHeight', 'get').mockReturnValue(800);
    const props = fixture(600, 700);
    const { rerender } = render(<SlashCommandSuggestions {...props} items={commands} />);
    const menu = screen.getByLabelText('Slash commands');
    expect(menu.style.bottom).toBe('204px');
    expect(menu.style.top).toBe('');
    rerender(<SlashCommandSuggestions {...props} items={commands.slice(0, 1)} />);
    expect(menu.style.bottom).toBe('204px');
    fireEvent.click(screen.getByRole('option'));
    expect(props.onSelect).toHaveBeenCalledWith(commands[0]);
    props.anchorRef.current.getBoundingClientRect = () => ({ top: 20, bottom: 120, left: 20, width: 500 }) as DOMRect;
    fireEvent.resize(window);
    expect(menu.style.top).toBe('124px');
    expect(menu.style.bottom).toBe('');
  });
});

const list = [{ name: '/compact', description: '' }, { name: '/mcp', description: '' }, { name: '/clear', description: '' }];
const skills = [{ id: '1', name: 'My clip', slug: 'my-clip' }, { id: '2', name: 'clear', slug: 'clear' }];

describe('slash menu', () => {
  it('lists commands before skills, better matches first, and a name once', () => {
    expect(slashItems('/', list, skills).map(item => item.name)).toEqual(['/compact', '/mcp', '/clear', '/my-clip']);
    expect(slashItems('/c', list, skills).map(item => item.name)).toEqual(['/compact', '/clear', '/mcp', '/my-clip']);
    expect(slashItems('/clear now', list, skills)).toEqual([]);
    expect(slashItems('text', list, skills)).toEqual([]);
  });

  it('moves, picks and closes with the keyboard', () => {
    const pick = vi.fn();
    const { result, rerender } = renderHook(({ text }) => useSlashMenu(text, list, skills, pick), { initialProps: { text: '/' } });
    const press = (key: string, extra = {}) => {
      const event = { key, preventDefault: vi.fn(), nativeEvent: { isComposing: false }, ...extra } as any;
      let used = false;
      act(() => { used = result.current.handleKey(event); });
      return used;
    };
    press('ArrowUp');
    expect(result.current.index).toBe(3);
    press('ArrowDown'); press('ArrowDown');
    expect(press('Enter')).toBe(true);
    expect(pick).toHaveBeenLastCalledWith(expect.objectContaining({ name: '/mcp' }));
    expect(press('Enter', { shiftKey: true })).toBe(false);
    expect(press('Enter', { nativeEvent: { isComposing: true } })).toBe(false);
    expect(press('Escape')).toBe(true);
    expect(result.current.items).toEqual([]);
    expect(press('Enter')).toBe(false);
    rerender({ text: '/mcp' });
    expect(result.current.items).toHaveLength(1);
    expect(press('Enter')).toBe(false); // typed in full: send it
    expect(press('Tab')).toBe(true);
  });
});
