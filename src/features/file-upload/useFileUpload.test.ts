import { expect, it, vi } from 'vitest';
import { waitFor } from '@testing-library/react';
import { uploadFile } from '../../api';
import type { PendingFile } from '../../components/FileUploadPreview';
import { useFileUpload } from './useFileUpload';

vi.mock('../../api', () => ({ uploadFile: vi.fn() }));
vi.mock('../message-list/MessageList', () => ({ draftsStore: new Map() }));

it.each([null, 'existing'])('settles every web attachment independently with conversation %s', async activeId => {
  let files: PendingFile[] = [];
  const navigate = vi.fn();
  const { handleFilesSelected, handleRemoveFile } = useFileUpload({
    activeId, pendingFiles: files, setPendingFiles: update => { files = update(files); },
    currentModelString: 'm', researchMode: false, isModelSelectable: () => true,
    resolveModelForNewChat: () => 'm', onNewChat: vi.fn(), navigate,
    inputTextRef: { current: 'draft' }, textareaHeightRef: { current: 40 }, inputBarBaseHeight: 40,
  });
  const batch = ['first.txt', 'second.txt'].map(name => new File(['x'], name, { type: 'text/plain' }));
  const uploaded = { fileId: 'upload-id', fileName: 'second.txt', fileType: 'text' as const, mimeType: 'text/plain', size: 1 };
  vi.mocked(uploadFile).mockReset().mockRejectedValueOnce(new Error('denied')).mockResolvedValue(uploaded);
  handleFilesSelected(batch);
  expect(uploadFile).toHaveBeenCalledTimes(2);
  expect(uploadFile).toHaveBeenLastCalledWith(batch[1], expect.any(Function), activeId ?? undefined);
  await waitFor(() => expect(files.map(f => f.status)).toEqual(['error', 'done']));
  expect(files[0].error).toBe('denied');
  expect(files[1].fileId).toBe('upload-id');
  handleRemoveFile(files[0].id);
  handleFilesSelected([batch[0]]);
  await waitFor(() => expect(files.map(f => f.status)).toEqual(['done', 'done']));
  expect(navigate).not.toHaveBeenCalled();
});
