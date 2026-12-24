import { render, screen } from '@testing-library/react';
import { expect, it } from 'vitest';
import PageTitle, { TitleBarSlot } from './PageTitle';

it('shows a page title once: in the phone title bar, or else in the page', () => {
  const bar = document.body.appendChild(document.createElement('div'));
  const page = (slot: HTMLElement | null) => <TitleBarSlot.Provider value={slot}><PageTitle as="h2">Memory</PageTitle></TitleBarSlot.Provider>;
  const { rerender } = render(page(null));
  expect(screen.getByRole('heading', { level: 2, name: 'Memory' })).toHaveClass('page-title');
  rerender(page(bar));
  expect(screen.getAllByRole('heading')).toHaveLength(1);
  expect(bar).toContainElement(screen.getByRole('heading', { level: 1, name: 'Memory' }));
  bar.remove();
});
