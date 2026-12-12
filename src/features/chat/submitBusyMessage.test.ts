import { beforeEach, expect, it, vi } from 'vitest';
import { attachmentBlock, submitBusyMessage } from './submitBusyMessage';
import { useBusySendStore } from '../../stores/useBusySendStore';
import type { PendingFile } from '../../components/FileUploadPreview';
import { readFile } from '@tauri-apps/plugin-fs';

vi.mock('@tauri-apps/plugin-fs', () => ({ readFile: vi.fn() }));

beforeEach(() => vi.restoreAllMocks());

it.each(['%PDF-1.5', 'RIFF1234WAVE', '0000ftypisom', 'fLaC'])('snapshots %s bytes even with a misleading image name', async signature => {
  const file = new File([signature], 'clip.png', { type: 'image/png' });
  const pending = { file, fileName: file.name, fileType: 'image', size: file.size, mimeType: file.type, status: 'done' } as PendingFile;
  expect(await attachmentBlock(pending)).toMatchObject({ type: 'attachment', source: { data: btoa(signature) } });
  await expect(attachmentBlock({ ...pending, size: 17 * 1024 * 1024 })).rejects.toThrow('browser uploads are limited to 16 MiB');
});

function nativeFile(name: string, mimeType: string): PendingFile {
  return { id: name, fileId: `local:${name}`, fileName: name, mimeType, file: new File([], name),
    storedPath: `/selected/${name}`, size: 3, progress: 100, status: 'done' };
}

it('does not silently send a caption when the video signature is missing', async () => {
  const pending = { ...nativeFile('bad.mp4', 'video/mp4'), fileId: 'upload', file: new File(['bad'], 'bad.mp4') };
  await expect(attachmentBlock(pending)).rejects.toThrow('bad.mp4 not sent');
});

it('uses the captured local samples for immediate and queued delivery without reading a large original', async () => {
  vi.mocked(readFile).mockClear();
  const enqueue = vi.spyOn(useBusySendStore.getState(), 'enqueue').mockResolvedValue();
  const file = nativeFile('clip.mp4', 'video/mp4');
  file.size = 24 * 1024 * 1024;
  file.mediaBlock = { type: 'attachment', fileName: file.fileName, size: file.size,
    source: { type: 'media_ref', id: 'captured', media_type: file.mimeType } };
  expect(await attachmentBlock(file)).toEqual(file.mediaBlock);
  await submitBusyMessage('c', '', [file], 'queue');
  expect(enqueue).toHaveBeenCalledWith('c', [file.mediaBlock], 'next_turn');
  expect(readFile).not.toHaveBeenCalled();
});

it.each(['queue', 'steer'] as const)('sends selected native bytes, not placeholders, for %s', async behavior => {
  const enqueue = vi.spyOn(useBusySendStore.getState(), 'enqueue').mockResolvedValue();
  vi.mocked(readFile).mockImplementation(async path => {
    if (path === '/selected/a.txt') return new Uint8Array([97, 98, 99]);
    if (path === '/selected/b.png') return new Uint8Array([255, 216, 255]);
    throw new Error('unexpected path');
  });
  const files = [nativeFile('a.txt', 'text/plain'), nativeFile('b.png', 'image/png'),
    { ...nativeFile('c.png', 'image/png'), dataUrl: 'data:image/png;base64,YWJj' }];
  await submitBusyMessage('c', '', files, behavior);
  expect(enqueue).toHaveBeenCalledWith('c', [
    { type: 'attachment', fileName: 'a.txt', size: 3, source: { type: 'base64', media_type: 'text/plain', data: 'YWJj' } },
    { type: 'image_url', image_url: { url: 'data:image/jpeg;base64,/9j/' }, fileName: 'b.png', size: 3 },
    { type: 'image_url', image_url: { url: files[2].dataUrl }, fileName: 'c.png', size: 3 },
  ], behavior === 'queue' ? 'next_turn' : 'steer');
});

it('keeps the draft out of the queue if the selected original is missing or truncated', async () => {
  const enqueue = vi.spyOn(useBusySendStore.getState(), 'enqueue').mockResolvedValue();
  const file = nativeFile('notes.txt', 'text/plain');
  vi.mocked(readFile).mockRejectedValueOnce(new Error('missing')).mockResolvedValueOnce(new Uint8Array());
  await expect(submitBusyMessage('c', 'draft', [file], 'steer')).rejects.toThrow();
  await expect(submitBusyMessage('c', 'draft', [file], 'queue')).rejects.toThrow();
  expect(enqueue).not.toHaveBeenCalled();
});
it('sends next-turn and steer as backend admission modes, never stop/resend', async () => {
  const enqueue = vi.spyOn(useBusySendStore.getState(), 'enqueue').mockResolvedValue();
  await submitBusyMessage('a', 'next', [], 'queue');
  await submitBusyMessage('b', 'direction', [], 'steer');
  expect(enqueue.mock.calls).toEqual([['a', 'next', 'next_turn'], ['b', 'direction', 'steer']]);
});
it('reads image bytes before releasing composer ownership', async () => {
  const enqueue = vi.spyOn(useBusySendStore.getState(), 'enqueue').mockResolvedValue();
  await submitBusyMessage('a', 'image', [{ file: new File(['abc'], 'x.png', { type: 'image/png' }), fileType: 'image', mimeType: 'image/png', fileName: 'x.png', status: 'done' } as PendingFile], 'queue');
  expect(enqueue).toHaveBeenCalledWith('a', [{ type: 'text', text: 'image' }, { type: 'image_url', image_url: { url: 'data:image/png;base64,YWJj' }, fileName: 'x.png', size: 3 }], 'next_turn');
});
it('uses magic bytes when a queued image has a mislabelled extension', async () => {
  const enqueue = vi.spyOn(useBusySendStore.getState(), 'enqueue').mockResolvedValue();
  const webp = new Uint8Array([0x52, 0x49, 0x46, 0x46, 0x00, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50]);
  await submitBusyMessage('a', 'image', [{ file: new File([webp], '2.png', { type: 'image/png' }), fileType: 'image', mimeType: 'image/png', fileName: '2.png', status: 'done' } as PendingFile], 'queue');
  expect(enqueue).toHaveBeenCalledWith('a', [{ type: 'text', text: 'image' }, { type: 'image_url', image_url: { url: 'data:image/webp;base64,UklGRgAAAABXRUJQ' }, fileName: '2.png', size: 12 }], 'next_turn');
});
it('does not admit incomplete attachments', async () => {
  const enqueue = vi.spyOn(useBusySendStore.getState(), 'enqueue').mockResolvedValue();
  await expect(submitBusyMessage('a', 'draft', [{ status: 'uploading' } as PendingFile], 'queue')).rejects.toThrow('finish uploading');
  expect(enqueue).not.toHaveBeenCalled();
});

it('persists file bytes independently of upload IDs for reload and retry', async () => {
  const enqueue = vi.spyOn(useBusySendStore.getState(), 'enqueue').mockResolvedValue();
  const file = new File(['queue-file-content'], 'notes.txt', { type: 'text/plain' });
  await submitBusyMessage('a', 'read', [{ file, fileId: 'temporary-upload', fileName: file.name, mimeType: file.type, status: 'done' } as PendingFile], 'queue');
  expect(enqueue).toHaveBeenCalledWith('a', [{ type: 'text', text: 'read' }, {
    type: 'attachment', fileName: 'notes.txt', size: 18,
    source: { type: 'base64', media_type: 'text/plain', data: btoa('queue-file-content') },
  }], 'next_turn');
});
