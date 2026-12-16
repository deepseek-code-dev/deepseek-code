import { afterEach, expect, it } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import UserContentBlocks from './UserContentBlocks';

afterEach(cleanup);
it('restores a downloadable file from persisted bytes without showing base64 as text', () => {
  render(<UserContentBlocks content={JSON.stringify([{ type: 'attachment', fileName: 'notes.txt', size: 3,
    source: { type: 'base64', media_type: 'text/plain', data: 'YWJj' } }])} />);
  const link = screen.getByRole('link', { name: 'Download notes.txt' });
  expect(link.getAttribute('href')).toBe('data:application/octet-stream;base64,YWJj');
  expect(link.getAttribute('download')).toBe('notes.txt');
  expect(screen.getByText('3 B')).toBeTruthy();
  expect(screen.queryByText('YWJj')).toBeNull();
});

it('shows a replayed media reference without an unavailable image warning or a second upload card', () => {
  const media = { type: 'attachment', fileName: 'clip.bin', size: 16,
    source: { type: 'media_ref', media_type: 'audio/wav', id: 'opaque' } };
  const { rerender } = render(<UserContentBlocks content={[media]} />);
  expect(screen.getByText('clip.bin')).toBeTruthy();
  expect(screen.getByText('audio/wav')).toBeTruthy();
  expect(screen.queryByRole('note')).toBeNull();
  expect(screen.queryByText('opaque')).toBeNull();
  for (const source of [media.source, { type: 'base64', data: 'YWJj' }]) {
    rerender(<UserContentBlocks content={[{ ...media, source }, { type: 'text', text: 'Listen' }]}
      attachments={[{ file_name: 'clip.bin', file_size: 16 }]} />);
    expect(screen.queryByText('clip.bin')).toBeNull();
    expect(screen.getByText('Listen')).toBeTruthy();
  }
});
