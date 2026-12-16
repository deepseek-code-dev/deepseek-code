export function inlineLimit(name: string, size: number) {
  if (size > 16 * 1024 * 1024) {
    return `${name} not sent: browser uploads are limited to 16 MiB. Use the Desktop file picker for larger media.`;
  }
}
