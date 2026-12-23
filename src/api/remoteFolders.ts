import { request } from './client';
import type { DirectoryListing } from './directories';

/** Known SSH hosts, and the local directories that stand for remote folders. */
export interface RemoteFolders {
  hosts: string[];
  folders: Record<string, string>;
}

/** A host this computer has never logged in to answers with its key first. */
export type RemoteListing = DirectoryListing | { unknown_key: string };

export async function getRemoteFolders(): Promise<RemoteFolders> {
  return (await request('/filesystem/remote')).json();
}

export async function listRemoteDirectories(host: string, path?: string, hidden = false, acceptKey = false): Promise<RemoteListing> {
  return (await request('/filesystem/remote/directories', {
    method: 'POST',
    body: JSON.stringify({ host, path, hidden, accept_key: acceptKey }),
  })).json();
}

/** Returns the local directory that stands for the folder, and how to show it. */
export async function openRemoteFolder(host: string, path: string): Promise<{ path: string; label: string }> {
  return (await request('/filesystem/remote/open', { method: 'POST', body: JSON.stringify({ host, path }) })).json();
}
