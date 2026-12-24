/** Index in the visited paths of the page before the current one, or -1. Other views of the same page are skipped. */
export function pageBefore(visited: string[], index: number): number {
  const page = (path: string) => path.split('?')[0];
  for (let i = index - 1; i >= 0; i--) {
    if (page(visited[i]) !== page(visited[index])) return i;
  }
  return -1;
}

/** On phones the settings are a list, a page, and for providers one entry: the address one level up, or null. */
export function settingsParent(pathname: string, search: string): string | null {
  const params = new URLSearchParams(search);
  const tab = params.get('tab');
  if (pathname !== '/settings' || !tab) return null;
  return params.get('provider') ? `/settings?tab=${tab}` : '/settings';
}
