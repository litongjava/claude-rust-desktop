# Computer Use JS API Reference (`cua_js`)

`cua_js` executes ES2020+ JavaScript (with top-level `await`) inside an isolated QuickJS REPL sandbox. Plain JavaScript works directly; there is no filesystem, network, or process access outside `cua.*` and `nodeRepl.*`.

```typescript
type Rect = { x: number; y: number; width: number; height: number };

type DiagnosticsReport = {
  platform: "macos" | "windows" | "linux" | string;
  accessibility_trusted?: boolean;
  screen_recording_granted?: boolean;
  screen_locked?: boolean;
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
  screenshot_size: { width: number; height: number } | null;
  tree_truncated: boolean;
  element_count: number;
  rendered_tree: string;
  notes: string[];
};

type ActionOutcome = {
  delivered: boolean;
  summary: string;
  note: string | null;
  snapshot: AppSnapshot | null;
};

type ObserveOptions = {
  windowId?: string;
  includeAX?: boolean;
  includeScreenshot?: boolean;
  disableDiffing?: boolean;
  maxTreeNodes?: number;
  maxTreeDepth?: number;
  textLimit?: number | "max";
};

interface AppHandle {
  readonly app: string;
  readonly windowId: string | null;
  listWindows(): Promise<{ app: string; windows: WindowSummary[] }>;
  getState(opts?: ObserveOptions): Promise<AppSnapshot>;
  getAXState(opts?: ObserveOptions): Promise<AppSnapshot>;
  getScreenshot(opts?: ObserveOptions): Promise<AppSnapshot>;
  getAXStateAndScreenshot(opts?: ObserveOptions): Promise<AppSnapshot>;
  findElements(query: string, opts?: ObserveOptions): Promise<Array<{ index: number; role: string; line: string }>>;
  click(
    target: number | [number, number] | { element_index?: number; x?: number; y?: number },
    opts?: { windowId?: string; button?: "left" | "right" | "middle"; clickCount?: number },
  ): Promise<ActionOutcome>;
  performSecondaryAction(elementIndex: number, action: string, opts?: { windowId?: string }): Promise<ActionOutcome>;
  scroll(
    direction: "up" | "down" | "left" | "right",
    opts?: { windowId?: string; pages?: number; elementIndex?: number; x?: number; y?: number },
  ): Promise<ActionOutcome>;
  drag(fromX: number, fromY: number, toX: number, toY: number, opts?: { windowId?: string }): Promise<ActionOutcome>;
  typeText(text: string, opts?: { windowId?: string }): Promise<ActionOutcome>;
  pressKey(key: string, opts?: { windowId?: string }): Promise<ActionOutcome>;
  setValue(elementIndex: number, value: string, opts?: { windowId?: string }): Promise<ActionOutcome>;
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
