import { shortPath } from './FileChangeView';
import { rawText, toolInput } from './model';

/** One main argument of a tool call: `lines` in full, `short` for the one-line row. */
export interface ToolArgument { name: string; lines: string[]; short: string }

/** The arguments worth showing, in order. Tools that are not listed show their first simple arguments. */
const MAIN: Record<string, string[]> = {
  webfetch: ['url', 'urls', 'prompt'],
  webfetchhttp: ['url', 'origin'],
  websearch: ['query', 'queries', 'allowed_domains'],
  read: ['file_path', 'path', 'files'],
  write: ['file_path', 'path'], edit: ['file_path', 'path'], multiedit: ['file_path', 'path'], notebookedit: ['notebook_path'],
  applypatch: ['patch'],
  grep: ['pattern', 'searches', 'path', 'glob'],
  glob: ['pattern', 'patterns', 'searches', 'path'],
  listdir: ['path'],
  bash: ['commands'],
  sqlite: ['sql', 'path'],
  ssh: ['action', 'name', 'host', 'command'],
  lsp: ['operation', 'filePath', 'line', 'query'],
  contextsearch: ['query', 'range', 'role'],
  agent: ['description', 'subagent_type', 'prompt'], task: ['description', 'subagent_type', 'prompt'],
  sendmessage: ['operation', 'to', 'message'],
  skill: ['skill', 'skills', 'args'],
  toolload: ['names'],
  todowrite: ['todos'],
  askuserquestion: ['questions'],
  taskupdate: ['handledFailures', 'taskId', 'status', 'subject'],
  taskinput: ['task_id'],
  croncreate: ['cron', 'prompt'],
  imnotify: ['action', 'channel', 'text'],
  restart: ['reason'],
};
const GENERIC_LIMIT = 3;
const SHORT_LIMIT = 100;
const PATH = /^(file_?path|path|notebook_path|cwd|projectPath)$/i;
const SECRET = /pass(word|wd|phrase|code)?$|secret|token|api_?key|credential|authorization|cookie/i;

const oneLine = (text: string) => text.trim().replace(/\s+/g, ' ');
const clip = (text: string) => { const chars = [...text]; return chars.length > SHORT_LIMIT ? `${chars.slice(0, SHORT_LIMIT).join('')}…` : text; };
const present = (value: unknown) => value != null && value !== '' && !(Array.isArray(value) && !value.length);

function range(item: any): string {
  const start = Number(item.offset);
  const limit = Number(item.limit);
  if (!(start > 0) && !(limit > 0)) return '';
  const first = start > 0 ? start : 1;
  return `:${first}-${limit > 0 ? first + limit - 1 : ''}`;
}
/** The telling part of one entry of a batched call. */
function entry(item: any): string {
  if (item == null || typeof item !== 'object') return rawText(item);
  if (item.file_path) return `${item.file_path}${range(item)}`;
  if (present(item.pattern) || present(item.patterns)) {
    const pattern = present(item.pattern) ? rawText(item.pattern) : [item.patterns].flat().map(rawText).join(', ');
    return [pattern, item.path].filter(present).join('  ');
  }
  return rawText(item.command ?? item.question ?? item.content ?? item.skill ?? item.url ?? item.query ?? item.name ?? item.path ?? item);
}
function shortEntry(item: any, path: boolean): string {
  if (item && typeof item === 'object') {
    if (item.file_path) return `${shortPath(String(item.file_path))}${range(item)}`;
    if (present(item.pattern) || present(item.patterns)) return entry({ pattern: item.pattern, patterns: item.patterns });
  }
  return path ? shortPath(rawText(item)) : entry(item);
}
const patchedFiles = (patch: string) =>
  [...patch.matchAll(/^\*\*\* (?:Add|Update|Delete) File: (.+)$/gm)].map(match => match[1].trim());

function argument(name: string, value: any, input: any): ToolArgument {
  const path = PATH.test(name);
  let items: any[] = Array.isArray(value) ? value : [value];
  const lines = items.map(entry);
  if (path && lines.length === 1) lines[0] += range(input);
  if (name === 'patch' && typeof value === 'string') {
    const files = patchedFiles(value);
    if (files.length) return { name, lines, short: more(files.map(shortPath)) };
  }
  // The step being worked on says more than the first one.
  if (name === 'todos') items = [items.find(item => item?.status === 'in_progress') ?? items[0], ...items.slice(1)];
  const short = items.map(item => shortEntry(item, path));
  if (path && short.length === 1) short[0] += range(input);
  return { name, lines, short: more(short) };
}
function more(items: string[]): string {
  return clip(oneLine(items[0] ?? '')) + (items.length > 1 ? ` +${items.length - 1}` : '');
}

/** The main arguments of a call; the complete ones stay available through copy, verbose details and the inspector. */
export function toolArguments(tool: any): ToolArgument[] {
  const input = toolInput(tool);
  if (!input || typeof input !== 'object' || Array.isArray(input)) return [];
  const listed = MAIN[String(tool.name || '').replace(/_/g, '').toLowerCase()];
  const chosen = listed?.filter(name => present(input[name])) ?? [];
  if (chosen.length) return chosen.map(name => argument(name, input[name], input));
  return Object.keys(input)
    .filter(name => present(input[name]) && !SECRET.test(name)
      && (typeof input[name] !== 'object' || (Array.isArray(input[name]) && input[name].every((item: unknown) => typeof item !== 'object'))))
    .slice(0, GENERIC_LIMIT)
    .map(name => argument(name, input[name], input));
}

/** The text after the tool name in a collapsed row; empty when there is nothing to tell. */
export function toolSummary(tool: any): string {
  const input = toolInput(tool);
  const name = String(tool.name || '');
  const args = toolArguments(tool);
  if (/^(Agent|Task)$/i.test(name)) return args.filter(arg => arg.name !== 'prompt' || args.length === 1).map(arg => arg.short).join(' · ');
  if (!name.startsWith('mcp__') && typeof input.description === 'string' && input.description.trim()) return oneLine(input.description);
  const code = input.command ?? input.cmd ?? input.script ?? input.code ?? input.source;
  if (typeof code === 'string' && code.trim() && !/^ssh$/i.test(name)) return clip(code.trim().split('\n')[0]);
  const known = MAIN[name.replace(/_/g, '').toLowerCase()];
  // An unknown tool's values need their names to make sense.
  return args.map(arg => known || args.length === 1 ? arg.short : `${arg.name}: ${arg.short}`).join(' · ');
}
