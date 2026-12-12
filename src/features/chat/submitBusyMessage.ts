import type { PendingFile } from '../../components/FileUploadPreview';
import { useBusySendStore } from '../../stores/useBusySendStore';
import { readImageDataUrl, type UserContent } from '../../utils/userContent';
import { inlineLimit } from '../file-upload/inlineLimit';

// The native picker registers a zero-copy reference. Snapshot it for replay.
async function attachmentFile(file: PendingFile): Promise<File> {
  if (!file.fileId?.startsWith('local:')) return file.file;
  let bytes: Uint8Array<ArrayBuffer>;
  if (file.dataUrl?.startsWith('data:image/')) {
    bytes = Uint8Array.from(atob(file.dataUrl.split(',')[1]), ch => ch.charCodeAt(0));
  } else {
    if (!file.storedPath) throw new Error(`Cannot read attachment: ${file.fileName}`);
    const { readFile } = await import('@tauri-apps/plugin-fs');
    bytes = await readFile(file.storedPath);
  }
  if (bytes.length !== file.size) throw new Error(`Attachment changed. Select it again: ${file.fileName}`);
  return new File([bytes], file.fileName, { type: file.mimeType });
}

export async function attachmentBlock(file: PendingFile, includeText = false) {
  if (file.status !== 'done') throw new Error('Wait for attachments to finish uploading.');
  if (file.source === 'github') throw new Error('Repository attachments cannot be queued. Send a text instruction referencing the repository.');
  if (file.fileId?.startsWith('local:') && file.mediaBlock) return file.mediaBlock;
  const limit = inlineLimit(file.fileName, file.size);
  if (limit) throw new Error(limit);
  const original = await attachmentFile(file);
  const { url, data, mediaType } = await readImageDataUrl(original, `Cannot read attachment: ${file.fileName}`);
  // The core checks the signature again and determines the actual stream type.
  const head = atob(data.slice(0, 16));
  const media = /^(%PDF-|ID3|fLaC|OggS|\x1a\x45\xdf\xa3|\xff[\xe0-\xff])/.test(head)
    || head.slice(4, 8) === 'ftyp' || (head.startsWith('RIFF') && ['WAVE', 'AVI '].includes(head.slice(8, 12)));
  if (!media && (file.fileType === 'image' || mediaType.startsWith('image/'))) {
    return { type: 'image_url', image_url: { url }, fileName: file.fileName, size: original.size };
  }
  if (!media && (/^(audio\/|video\/|application\/pdf)/.test(file.mimeType) || /\.(pdf|mp3|wav|flac|ogg|m4a|mp4|mov|webm|avi)$/i.test(file.fileName))) {
    throw new Error(`${file.fileName} not sent: unrecognized media format.`);
  }
  if (!includeText && !media) return null;
  return { type: 'attachment', fileName: file.fileName, size: original.size,
    source: { type: 'base64', media_type: file.mimeType || 'application/octet-stream', data } };
}

export async function submitBusyMessage(
  conversationId: string,
  text: string,
  files: PendingFile[],
  behavior: 'queue' | 'steer',
) {
  const blocks: Record<string, any>[] = [];
  if (text) blocks.push({ type: 'text', text });
  for (const file of files) {
    const block = await attachmentBlock(file, true);
    if (block) blocks.push(block);
  }
  const content: UserContent = files.length ? blocks : text;
  await useBusySendStore.getState().enqueue(conversationId, content, behavior === 'steer' ? 'steer' : 'next_turn');
  return content;
}
