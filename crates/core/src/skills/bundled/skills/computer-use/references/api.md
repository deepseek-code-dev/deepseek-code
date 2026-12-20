# Computer Use JS API Reference (`cua_js`)

`cua_js` executes ES2020+ JavaScript (with top-level `await`) inside an isolated QuickJS REPL sandbox. Plain JavaScript works directly; there is no filesystem, network, or process access outside `cua.*` and `nodeRepl.*`.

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
  tree_truncated: boolean;
  element_count: number;
  rendered_tree: string;
  notes: string[];
};

type ActionOutcome = {
  delivered: boolean;
  summary: string;
  // Absent when there is nothing to report.
  note?: string;
  snapshot?: AppSnapshot;
};

type ObserveOptions = {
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

interface AppHandle {
  readonly app: string;
  readonly windowId: string | null;
  listWindows(): Promise<{ app: string; windows: WindowSummary[] }>;
  getState(opts?: ObserveOptions): Promise<AppSnapshot>;
  getAXState(opts?: ObserveOptions): Promise<AppSnapshot>;
  getScreenshot(opts?: ObserveOptions): Promise<AppSnapshot>;
  getAXStateAndScreenshot(opts?: ObserveOptions): Promise<AppSnapshot>;
  findElements(query: string, opts?: ObserveOptions): Promise<Array<{
    index: number; role: string; line: string;
    // Older desktop helpers only return the three fields above.
    enabled?: boolean; editable?: boolean; frame?: Rect; actions?: string[];
  }>>;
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
