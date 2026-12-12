import type { PendingFile } from '../../components/FileUploadPreview';
import { useBusySendStore } from '../../stores/useBusySendStore';
import { readImageDataUrl, type UserContent } from '../../utils/userContent';

// The native picker registers a zero-copy reference. Only busy sends need
// an independent snapshot for replay after the original has gone away.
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

export async function submitBusyMessage(
  conversationId: string,
  text: string,
  files: PendingFile[],
  behavior: 'queue' | 'steer',
) {
  const blocks: Record<string, any>[] = [];
  if (text) blocks.push({ type: 'text', text });
  for (const file of files) {
    if (file.status !== 'done') throw new Error('Wait for attachments to finish uploading.');
    const original = await attachmentFile(file);
    if (file.fileType === 'image' || file.mimeType.startsWith('image/')) {
      const { url } = await readImageDataUrl(original, `Cannot read image: ${file.fileName}`);
      blocks.push({ type: 'image_url', image_url: { url }, fileName: file.fileName, size: original.size });
    } else {
      if (file.source === 'github') throw new Error('Repository attachments cannot be queued. Send a text instruction referencing the repository.');
      const data = await new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result).split(',')[1]);
        reader.onerror = () => reject(new Error(`Cannot read attachment: ${file.fileName}`));
        reader.readAsDataURL(original);
      });
      blocks.push({ type: 'attachment', fileName: file.fileName, size: original.size,
        source: { type: 'base64', media_type: file.mimeType || 'application/octet-stream', data } });
    }
  }
  const content: UserContent = files.length ? blocks : text;
  await useBusySendStore.getState().enqueue(conversationId, content, behavior === 'steer' ? 'steer' : 'next_turn');
  return content;
}
