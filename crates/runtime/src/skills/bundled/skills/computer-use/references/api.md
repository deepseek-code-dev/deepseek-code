# Computer Use JS API Reference (`cua_js`)

`cua_js` executes ES2020+ JavaScript (with top-level `await`) inside an isolated QuickJS REPL sandbox. Plain JavaScript works directly; there is no filesystem, network, or process access outside `cua.*` and `nodeRepl.*`.

On Linux X11, use `getAXTree` to inspect **one** bound window without a screenshot or rendered tree. Check `window_focused`, the root's active state and the target's live flags before input. Password nodes and their descendants omit content. A missing optional attribute is not a negative assertion. `waitForAX` refreshes the same window until a read-only predicate returns exactly `true` (default 150 ms interval, 5 s deadline; allowed 50–5000 ms and 1–120000 ms). Each native read gets the remaining budget. Keep predicates short and use a longer outer `timeout_ms`. Each refresh replaces element indexes; never retry input in the predicate. Keep full trees inside JS and return only the needed observation.

`cua.diagnostics().ready` concerns the desktop. Use `await app.diagnostics()` to check the actual target. Prefer `findMany` for several queries or `const s = await app.snapshot(); s.find('Save')` for local searches. These search the same password-safe display text as `findElements`. `complete:false` means a missing match is inconclusive; check `status` and `notes`. Re-read after UI changes. `clickAndWait` requires a unique enabled primary action and a new, exact expected name and role in the same window. Never replay an unverified click.

A trusted personal skill can supply a reviewed async function body in `<data-dir>/skills/<name>/scripts/cua.js`. Pass the exact tool input `{"code":"cua.runSkill()","display":":77","skill":"demo","sha256":"<64 lowercase hex digits from the reviewed skill>","args":{"mode":"inspect"}}` on an authorized display. This is a host command, not a JS method. The script runs once in a fresh CUA VM; `args` is JSON data, not source text. No arbitrary paths, links, Vault references or secrets. Do not replace the expected hash on a mismatch. The regular REPL's display and globals are unchanged; refresh its AX indexes after any desktop change.

```typescript
type Rect = { x: number; y: number; width: number; height: number };

type DiagnosticsReport = {
  platform: "macos" | "windows" | "linux" | string;
  accessibility_trusted?: boolean;
  screen_recording_granted?: boolean;
  screen_locked?: boolean;
  via_helper?: boolean;
  supports_element_query?: boolean;
  visible_window_count?: number;
  ready: boolean;
  hints: string[];
};

type AppSummary = {
  name: string;
  pid: number;
  bundle_id?: string;
  process_name?: string;
  window_count: number;
};

type WindowSummary = {
  window_id: string;
  title: string;
  pid: number;
  app_name: string;
  bounds: Rect;
  minimized: boolean;
  focused: boolean;
};

type AppSnapshot = {
  app: string;
  pid: number;
  window_id: string;
  window_title: string;
  window_bounds: Rect;
  include_ax: boolean;
  include_screenshot: boolean;
  has_screenshot: boolean;
  screenshot_size?: { width: number; height: number }; // of the attached image; the saved file can be larger
  settled?: boolean; // only with settle: false means still changing at timeoutMs
  ax_status?: string;
  profile?: { total_ms: number; screenshots: number; nodes_scanned: number };
  tree_truncated: boolean;
  element_count: number;
  rendered_tree: string;
  notes: string[];
};

// Linux X11. Stable within the lifetime of the native accessible, not across
// recreation. Use id only to compare, index only from the latest full tree.
type AXNode = {
  index: number; id: string; parent?: number; depth: number; role: string; frame: Rect;
  enabled: boolean; editable: boolean; focused: boolean; is_password: boolean;
  states: string[]; // active, showing, visible, selected, busy, stale, defunct, readOnly
  name?: string; text?: string; text_truncated?: boolean;
  actions?: string[]; primary_action?: string; interfaces?: string[];
  attributes?: Record<string, string>; // selected AT-SPI attributes, not HTML
  url?: string; // HTTP(S) web document/link route without query, fragment or credentials
  undescribed_children?: number; // children the app lists but gives no data for, such as some search rows; take a screenshot to see them
};
type AXTree = Omit<AppSnapshot, 'rendered_tree'> & { nodes: AXNode[]; window_focused: boolean };

type ActionOutcome = {
  delivered: boolean;
  summary: string;
  // Absent when there is nothing to report.
  note?: string;
  snapshot?: AppSnapshot;
};

type Match = {
  index: number; role: string; line: string;
  name?: string; value?: string; focused?: boolean; // use these, do not parse line
  enabled?: boolean; editable?: boolean; frame?: Rect; actions?: string[];
};
type SearchInfo = Pick<AppSnapshot, 'pid' | 'window_id' | 'tree_truncated' | 'notes' | 'profile'> & {
  scanned: number; complete: boolean; status: string;
};
type SearchOptions = ObserveOptions & { strict?: boolean };
type ObserveOptions = {
  fallbackScreenshot?: boolean; // empty AX: defaults true in getAXState, false in searches
  profile?: boolean; // observation costs, not model round trips
  windowId?: string;
  includeAX?: boolean;
  includeScreenshot?: boolean;
  disableDiffing?: boolean;
  maxTreeNodes?: number;
  maxTreeDepth?: number;
  textLimit?: number | "max";
  // Screenshots only: wait until the window differs from the last screenshot
  // (at most changeMs, default 300) and then stops changing (timeoutMs, default 2000).
  settle?: boolean;
  changeMs?: number;
  timeoutMs?: number;
  // Attach this screenshot too, not only the last one of the call (at most 5).
  keep?: boolean;
};

// Linux X11. Waits (default 10 s) for one visible, enabled match, then sends input once.
type LocatorOptions = { timeoutMs?: number; intervalMs?: number };
interface Finders {
  // ARIA role names (button, link, textbox, checkbox, ...), 'password', or an AT-SPI role.
  // Strings match part of the name, ignoring case; exact:true or a RegExp for more.
  // scope: 'page' (default in a browser) or 'window' with toolbar and prompts.
  getByRole(role: string, opts?: { name?: string | RegExp; exact?: boolean; scope?: 'page' | 'window' }): Locator;
  getByLabel(text: string | RegExp, opts?: { exact?: boolean; scope?: 'page' | 'window' }): Locator;
  getByText(text: string | RegExp, opts?: { exact?: boolean; scope?: 'page' | 'window' }): Locator;
}
interface Locator extends Finders {
  first(): Locator; last(): Locator; nth(index: number): Locator;
  click(opts?: LocatorOptions): Promise<ActionOutcome>;
  fill(value: string, opts?: LocatorOptions): Promise<void>; // several lines only in Chrome pages on Linux X11; checks the result; never passwords
  press(key: string, opts?: LocatorOptions): Promise<ActionOutcome>; // the control must have the focus
  waitFor(opts?: LocatorOptions & { state?: 'visible' | 'hidden' }): Promise<void>;
  textContent(opts?: LocatorOptions): Promise<string>; inputValue(opts?: LocatorOptions): Promise<string>;
  isEnabled(opts?: LocatorOptions): Promise<boolean>;
  // These look once and do not wait for a match.
  isVisible(): Promise<boolean>; count(): Promise<number>; allTextContents(): Promise<string[]>;
}

interface AppHandle extends Finders {
  // Linux X11 browsers: types the address, waits until the page has loaded (default 30 s).
  goto(url: string, opts?: LocatorOptions): Promise<{ url: string; title: string; loading?: true }>; // loading: still fetching something, but the page has stood still and can be used
  // Linux X11: the whole page or its open dialog as text, once it has reacted and settled.
  // [12] in a line works with click(12) until the next read. Password values are left out.
  readPage(opts?: LocatorOptions & { maxChars?: number }): Promise<string>;
  url(opts?: LocatorOptions): Promise<string>; // address of the page shown, without query
  waitForURL(url: string | RegExp, opts?: LocatorOptions): Promise<string>; // part of the URL, without query
  readonly app: string;
  readonly windowId: string | null;
  listWindows(): Promise<{ app: string; windows: WindowSummary[] }>;
  // Linux X11 only, explicitly bound non-menu window. Refresh screenshots afterwards.
  fitWindow(): Promise<{ window_id: string; bounds: Rect }>;
  getState(opts?: ObserveOptions): Promise<AppSnapshot>;
  getAXState(opts?: ObserveOptions): Promise<AppSnapshot>;
  // Linux X11, AX only. Throws on missing/incomplete trees. Use textLimit:'max'
  // for exact comparisons. Missing text is not proof that a field is empty.
  getAXTree(opts?: ObserveOptions): Promise<AXTree>;
  // Use a read-only predicate. Lost window, predicate error and timeout throw.
  waitForAX(predicate: (tree: AXTree) => boolean | Promise<boolean>,
    opts?: ObserveOptions & { intervalMs?: number; timeoutMs?: number }): Promise<AXTree>;
  getScreenshot(opts?: ObserveOptions): Promise<AppSnapshot>;
  getAXStateAndScreenshot(opts?: ObserveOptions): Promise<AppSnapshot>;
  diagnostics(opts?: ObserveOptions): Promise<SearchInfo & { ax_ready: boolean }>;
  findElements(query: string, opts?: SearchOptions): Promise<Match[]>;
  findElementsDetailed(query: string, opts?: SearchOptions): Promise<SearchInfo & { matches: Match[] }>;
  snapshot(opts?: SearchOptions): Promise<SearchInfo & { find(query: string): Match[] }>;
  findMany(queries: string[], opts?: SearchOptions): Promise<SearchInfo & {
    results: Array<{query: string; matches: Match[]}>;
  }>;
  // Linux X11; no automatic retry. delivered is not proof of success.
  clickAndWait(opts: ObserveOptions & {
    target: {name: string; role: string}; expect: {name: string; role: string}; intervalMs?: number;
  }): Promise<{ delivered: boolean; verified: boolean; reason?: string; candidates?: number }>;
  click(
    target: number | [number, number] | { element_index?: number; x?: number; y?: number },
    opts?: { windowId?: string; button?: "left" | "right" | "middle"; clickCount?: number },
  ): Promise<ActionOutcome>;
  clickScreenshot(
    point: [number, number],
    opts?: { width?: number; height?: number; button?: "left" | "right" | "middle"; clickCount?: number },
  ): Promise<ActionOutcome>;
  performSecondaryAction(elementIndex: number, action: string, opts?: { windowId?: string }): Promise<ActionOutcome>;
  scroll(
    direction: "up" | "down" | "left" | "right",
    opts?: { windowId?: string; pages?: number; elementIndex?: number; x?: number; y?: number },
  ): Promise<ActionOutcome>;
  drag(fromX: number, fromY: number, toX: number, toY: number, opts?: { windowId?: string }): Promise<ActionOutcome>;
  // Input goes to the focused control of the window. Put \n in the text to press Enter (Linux).
  typeText(text: string, opts?: { windowId?: string }): Promise<ActionOutcome>;
  pressKey(key: string, opts?: { windowId?: string }): Promise<ActionOutcome>;
  setValue(elementIndex: number, value: string, opts?: { windowId?: string }): Promise<ActionOutcome>;
  // Linux X11 only. Insert non-secret UTF-8 once into a focused, empty, editable
  // non-password entry via AT-SPI EditableText or a directed plain-text drop on
  // supported Chromium. Use only with trusted editors: the page receives a drop
  // event and may act on it. No clipboard or Enter. Verifies exact readback.
  // A failure may leave a draft. Observe again, never retry or fall back.
  insertText(elementIndex: number, value: string, opts?: { windowId?: string }): Promise<ActionOutcome>;
  // Linux X11 only. Empty focused non-password Text field without EditableText,
  // unowned clipboard, 1–65536 UTF-8 bytes. Preserves newlines; never sends Enter.
  // A failure may leave a draft. Observe again, never replay or paste secrets.
  pasteText(elementIndex: number, value: string, opts?: { windowId?: string }): Promise<ActionOutcome>;
  waitForSettledState(opts?: { windowId?: string; settleMs?: number; timeoutMs?: number }): Promise<ActionOutcome>;
}

declare const cua: {
  diagnostics(): Promise<DiagnosticsReport>;
  requestPermission(kind?: "accessibility" | "screen_recording"): Promise<{ opened: boolean; diagnostics: DiagnosticsReport }>;
  listApps(): Promise<{ apps: AppSummary[]; platform: string }>;
  listWindows(app: string): Promise<{ app: string; windows: WindowSummary[] }>;
  // Linux X11. An ordinary Chrome (no debugging port, controls exposed) on a persistent
  // profile shared with the Browser tool. Reuses the profile's open window.
  // profile 'system': the user's everyday Chrome, in a new window.
  openBrowser(opts?: { profile?: string; url?: string; timeoutMs?: number; restart?: boolean /* Linux, profile 'system': restart with accessibility */ }): Promise<AppHandle>;
  getApp(
    app: string | { name?: string; app?: string; windowId?: string },
    opts?: { windowId?: string; initialState?: boolean },
  ): Promise<AppHandle>;
  waitForSettledState(app: string, opts?: { windowId?: string; settleMs?: number; timeoutMs?: number }): Promise<ActionOutcome>;
  createDesktop(name?: string): Promise<{ name: string; desktop_path: string; active: boolean }>;
  launchInDesktop(command: string, args?: string[]): Promise<{ pid: number; command: string; desktop_path: string }>;
  closeDesktop(opts?: { terminateProcesses?: boolean }): Promise<{ closed: boolean; desktop_name?: string; terminated_pids: number[] }>;
};

declare const nodeRepl: {
  write(value: unknown): void;
  emitImage(opts: { base64: string; mimeType?: string }): Promise<void>;
};
```
