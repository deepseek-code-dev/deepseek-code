import { useEffect, useState } from 'react';
import { getRemoteFolders } from '../../api/remoteFolders';

/** The local directory that stands for a remote folder. */
export const standsForRemote = (path: string) => /[\\/]remote[\\/][0-9a-f]{16}[\\/]/.test(path);

/** `host:/folder` for each path that stands for a remote folder, and a way to add one. */
export function useRemoteFolderLabels(paths: string[]) {
  const [labels, setLabels] = useState<Record<string, string>>({});
  const unnamed = paths.some(path => standsForRemote(path) && !labels[path]);
  useEffect(() => {
    if (!unnamed) return;
    let current = true;
    getRemoteFolders()
      .then(known => { if (current) setLabels(labels => ({ ...known.folders, ...labels })); })
      .catch(() => { /* The local path is shown instead. */ });
    return () => { current = false; };
  }, [unnamed]);
  return [labels, setLabels] as const;
}
