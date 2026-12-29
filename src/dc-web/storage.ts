import type { Message } from './agent';

export interface Workspace { files: Map<string, string>; messages: Message[]; revision: number }

// Only committed messages and files are durable. Never store provider details,
// pending requests, approval grants, or intermediate tool messages.
export async function workspace(next?: Workspace): Promise<Workspace> {
  const db = await new Promise<IDBDatabase>((resolve, reject) => {
    const open = indexedDB.open('dc-web', 1);
    open.onupgradeneeded = () => open.result.createObjectStore('workspace');
    open.onerror = () => reject(open.error);
    open.onsuccess = () => resolve(open.result);
  });
  try {
    return await new Promise<Workspace>((resolve, reject) => {
      const tx = db.transaction('workspace', next ? 'readwrite' : 'readonly');
      const store = tx.objectStore('workspace');
      const read = store.get('current');
      let result: Workspace;
      read.onsuccess = () => {
        result = read.result ?? { files: new Map(), messages: [], revision: 0 };
        if (!next) return;
        if (next.revision !== result.revision) { tx.abort(); return; }
        result = { files: next.files, messages: next.messages, revision: result.revision + 1 };
        store.put(result, 'current');
      };
      tx.oncomplete = () => resolve(result);
      tx.onabort = () => reject(tx.error ?? new Error('Workspace changed in another tab. Reload before continuing.'));
    });
  } finally { db.close(); }
}
