/**
 * Shared presentation for the Python and Node interpreter tools.
 *
 * Both tools run source from a file and return the managed-shell result shape
 * (stdout/stderr/exit_code) plus interpreter bookkeeping. Keep the preview and
 * result parsing here so the chat and trajectory views cannot drift.
 */

/** Exact tool names only: never treat an unrelated name containing "node". */
export function isInterpreterTool(name: string): boolean {
  return name === 'Python' || name === 'Node';
}

/** Language label for the code header. */
export function interpreterLanguage(name: string): string {
  return name === 'Node' ? 'javascript' : 'python';
}

/**
 * A bounded one-line label: the description, then a saved name or the first
 * nonblank source line. Each part is capped so a long line cannot stretch the
 * tool row.
 */
export function interpreterCallPreview(input: any, limit = 80): string {
  const description = typeof input?.description === 'string'
    ? input.description.trim().replace(/\s+/g, ' ')
    : '';
  const saved = typeof input?.save_name === 'string' ? input.save_name.trim() : '';
  const code = typeof input?.code === 'string'
    ? (input.code.split(/\r?\n/).map((line: string) => line.trim()).find((line: string) => line.length > 0) || '')
    : '';
  const detail = (saved || code).slice(0, limit);
  return [description.slice(0, limit), detail].filter(Boolean).join(' | ');
}

export interface InterpreterOutput {
  /** True when the result carries structured process fields. */
  structured: boolean;
  stdout: string;
  stderr: string;
  error: string;
  exitCode: number | null;
  signal: string;
  taskId: string;
  taskStatus: string;
  scriptPath: string;
  /** Raw display text for historical string results and unparsable values. */
  raw: string;
}

function text(value: unknown): string {
  return value == null ? '' : typeof value === 'string' ? value : JSON.stringify(value, null, 2);
}

function unstructured(raw: string): InterpreterOutput {
  return { structured: false, stdout: '', stderr: '', error: '', exitCode: null, signal: '', taskId: '', taskStatus: '', scriptPath: '', raw };
}

/**
 * Parse a Node/Python result. Accepts the structured JSON object, the same
 * document as a JSON string, and historical plain-string results (a JSON parse
 * failure or an `Error: ...` string falls back to raw text).
 */
export function interpreterOutput(value: unknown): InterpreterOutput {
  const raw = text(value);
  let result: any = value;
  if (typeof result === 'string') {
    const trimmed = result.trim();
    if (!trimmed.startsWith('{')) return unstructured(raw);
    try { result = JSON.parse(trimmed); } catch { return unstructured(raw); }
  }
  if (!result || typeof result !== 'object' || Array.isArray(result)) return unstructured(raw);
  if (![
    'stdout', 'stderr', 'exit_code', 'exitCode', 'signal', 'success', 'timed_out',
    'is_error', 'error', 'task_id', 'script_path', 'script_saved', 'interpreter', 'interpreter_source',
  ].some(key => key in result)) return unstructured(raw);
  const exit = result.exit_code ?? result.exitCode;
  const exitCode = exit != null && exit !== '' && Number.isFinite(Number(exit)) ? Number(exit) : null;
  return {
    structured: true,
    stdout: text(result.stdout),
    stderr: text(result.stderr),
    error: text(result.error),
    exitCode,
    signal: result.signal != null && result.signal !== '' ? String(result.signal) : '',
    taskId: typeof result.task_id === 'string' ? result.task_id : '',
    taskStatus: typeof result.status === 'string' ? result.status : '',
    scriptPath: typeof result.script_path === 'string' ? result.script_path : '',
    raw,
  };
}

/** Request/execution details shown with the code, independent of the output. */
export function interpreterDetailLines(input: any, output?: InterpreterOutput): string[] {
  const interpreter = typeof input?.interpreter === 'string' ? input.interpreter.trim() : '';
  const conda = typeof input?.conda === 'string' ? input.conda.trim() : '';
  const cwd = typeof input?.cwd === 'string' ? input.cwd.trim() : '';
  const saved = output?.scriptPath || (typeof input?.save_name === 'string' ? input.save_name.trim() : '');
  const env = input?.env && typeof input.env === 'object' && !Array.isArray(input.env)
    ? Object.entries(input.env as Record<string, string>)
    : [];
  const timeout = input?.timeout != null && input.timeout !== '' ? `${input.timeout} ms` : '';
  return [
    interpreter && `interpreter: ${interpreter}`,
    conda && `conda: ${conda}`,
    cwd && `cwd: ${cwd}`,
    saved && `saved: ${saved}`,
    ...env.map(([key, value]) => `${key}=${String(value)}`),
    timeout && `timeout: ${timeout}`,
    input?.run_in_background === true && 'background: yes',
  ].filter((line): line is string => typeof line === 'string' && line.length > 0);
}
