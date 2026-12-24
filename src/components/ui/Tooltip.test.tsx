import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import Tooltip from './Tooltip';

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { vi.useRealTimers(); });

const hover = () => {
  render(<><Tooltip content="Hide sidebar"><button>x</button></Tooltip><p>elsewhere</p></>);
  fireEvent.mouseEnter(screen.getByRole('button').parentElement!);
};

it('goes away when the pointer is elsewhere, even without a leave event', () => {
  hover();
  act(() => { vi.advanceTimersByTime(600); });
  expect(screen.getByText('Hide sidebar')).toBeInTheDocument();
  fireEvent.mouseMove(screen.getByText('elsewhere'));
  expect(screen.queryByText('Hide sidebar')).not.toBeInTheDocument();
});

it('does not appear after a click', () => {
  hover();
  fireEvent.mouseDown(screen.getByRole('button'));
  act(() => { vi.advanceTimersByTime(600); });
  expect(screen.queryByText('Hide sidebar')).not.toBeInTheDocument();
});
