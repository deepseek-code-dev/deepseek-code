import { extractTextContent } from '../../utils/messageHelpers';

const lines = (...parts: unknown[]) => parts.filter(part => typeof part === 'string' && part).join('\n');

/** The object of a result, and text that a hook added after it. */
function parse(value: unknown): { result: any; note: string } | null {
  if (typeof value !== 'string') return value && typeof value === 'object' && !Array.isArray(value) ? { result: value, note: '' } : null;
  const text = value.replace(/^Error: /, '');
  if (!text.startsWith('{')) return null;
  const end = text.lastIndexOf('\n}\n') + 2;
  for (const [json, note] of end > 1 ? [[text, ''], [text.slice(0, end), text.slice(end + 1)]] : [[text, '']]) {
    try {
      const result = JSON.parse(json);
      return result && typeof result === 'object' && !Array.isArray(result) ? { result, note } : null;
    } catch { /* The object can end before the text does. */ }
  }
  return null;
}

function searchResults(results: any[]): string {
  return results.map((item, index) => {
    const [title, url, snippet] = [item?.title, item?.url, item?.snippet].map(part => typeof part === 'string' ? part.trim() : '');
    return `${index + 1}. ${[title || url, title && url !== title ? url : '', snippet].filter(Boolean).join('\n   ')}`;
  }).join('\n');
}

function searchText(result: any): string | null {
  if (Array.isArray(result.groups)) {
    return result.groups.map((group: any) => lines(group?.query, group?.error || searchResults(Array.isArray(group?.results) ? group.results : []), group?.summary)).join('\n\n');
  }
  return Array.isArray(result.results) ? lines(searchResults(result.results), result.summary) : null;
}

function text(name: string, result: any): string | null {
  const content = typeof result.content === 'string' ? result.content : null;
  switch (name.toLowerCase().replace(/_/g, '')) {
    case 'read': {
      // Images have views of their own.
      if (content === null || 'image' in result) return null;
      return content;
    }
    case 'glob':
    case 'grep':
      return content;
    case 'websearch':
      return searchText(result) ?? content;
    case 'webfetch': {
      const body = content ?? (Array.isArray(result.content) ? extractTextContent(result.content) : null);
      const status = Number(result.status_code ?? result.status);
      const error = typeof result.error === 'string' ? result.error : '';
      if (body === null && !error) return null;
      return lines(status >= 400 ? `HTTP ${status}` : '', error, body);
    }
    case 'todowrite': {
      if (!Array.isArray(result.todos)) return null;
      const marks: Record<string, string> = { completed: '✓', in_progress: '▸' };
      return result.todos.map((todo: any) => `${marks[todo?.status] ?? '○'} ${todo?.content ?? ''}`).join('\n');
    }
    default:
      return null;
  }
}

/** What a built-in tool found or did, without the fields kept for programs. Null: show the result as it is. */
export function builtinToolText(name: string, value: unknown): string | null {
  const parsed = parse(value);
  if (!parsed) return null;
  const { result, note } = parsed;
  const shown = text(name, result);
  if (shown === null) return null;
  return lines(shown, result.error !== undefined && !/^web_?fetch$/i.test(name) && typeof result.error === 'string' ? result.error : '', note);
}
