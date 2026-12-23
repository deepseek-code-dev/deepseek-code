import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import Modal from './Modal';

it('keeps the focus in a field when its owner renders again, and closes with the latest handler', () => {
  const [first, latest] = [vi.fn(), vi.fn()];
  const view = (onClose: () => void) => <Modal isOpen onClose={onClose} title="Host"><input aria-label="host" /></Modal>;
  const { rerender } = render(view(first));
  expect(document.activeElement).toBe(screen.getByRole('dialog'));
  screen.getByLabelText('host').focus();
  rerender(view(latest));
  expect(document.activeElement).toBe(screen.getByLabelText('host'));
  fireEvent.keyDown(document, { key: 'Escape' });
  expect(first).not.toHaveBeenCalled();
  expect(latest).toHaveBeenCalledOnce();
});
