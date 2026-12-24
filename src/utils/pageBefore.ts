/** Index in the visited paths of the page before the current one, or -1. Other views of the same page are skipped. */
export function pageBefore(visited: string[], index: number): number {
  const page = (path: string) => path.split('?')[0];
  for (let i = index - 1; i >= 0; i--) {
    if (page(visited[i]) !== page(visited[index])) return i;
  }
  return -1;
}

/**
 * On phones the settings are a list, a page, and below it one provider, or a section of
 * Customize and one of its entries: the address one level up, or null.
 */
export function settingsParent(pathname: string, search: string): string | null {
  if (pathname !== '/settings' && pathname !== '/customize') return null;
  const params = new URLSearchParams(search);
  const deepest = ['item', 'section', 'provider', 'tab'].find(level => params.get(level));
  if (!deepest) return null;
  params.delete(deepest);
  return `${pathname}${params.size ? `?${params}` : ''}`;
}
