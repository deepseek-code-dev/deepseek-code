//! On-demand internal Computer Use JS REPL tools (`cua_js` and `cua_js_reset`).
//!
//! Uses the embedded QuickJS `ReplSession` (`crates/toolscript`) bound directly to
//! the cross-platform Rust `CuaSession` (`crates/computer-use`), avoiding exporting
//! 10+ discrete MCP tools into the model context while preserving JS variables and
//! Accessibility `element_index` state across calls.

use super::ToolDefinition;
use anyhow::{anyhow, Result};
#[cfg(target_os = "macos")]
use anyhow::Context as _;
use base64::Engine as _;
use deepseek_code_computer_use::contract::CHROMIUM_AX_HINT;
use deepseek_code_computer_use::{CuaSession, ScreenshotPayload, ToolDispatchResult};
use deepseek_code_toolscript::{
    Cancellation, ReplSession, ToolCallError, ToolCallHandler, ToolCallRequest, ToolScriptLimits,
};
#[cfg(not(target_os = "linux"))]
use once_cell::sync::OnceCell;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const CUA_JS_NAME: &str = "cua_js";
pub const CUA_JS_RESET_NAME: &str = "cua_js_reset";

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod browser;
#[cfg(target_os = "linux")]
pub mod next_step;
#[cfg(target_os = "linux")]
mod skill;

const CUA_PRELUDE_JS: &str = concat!("(() => {\n", include_str!("cua_repl/locators.js"), r#"
  const baseWrite = globalThis.nodeRepl.write;
  const send = globalThis.tools.call;
  const INPUTS = new Set(['click', 'perform_secondary_action', 'scroll', 'drag', 'type_text', 'press_key', 'set_value', 'insert_text', 'paste_text', 'open_url']);
  let inputs = 0;
  const call = (name, args) => {
    if (INPUTS.has(name)) inputs++;
    return send(name, args);
  };

  async function emitImage(opts) {
    if (!opts || typeof opts !== 'object') {
      throw new Error('emitImage requires { base64, mimeType? }');
    }
    const base64 = typeof opts.base64 === 'string' ? opts.base64 : '';
    if (!base64) {
      throw new Error('emitImage requires non-empty base64 string');
    }
    return await call('__emit_image', {
      base64,
      mime_type: typeof opts.mimeType === 'string' ? opts.mimeType : 'image/png',
    });
  }

  function compact(obj) {
    const out = {};
    for (const key of Object.keys(obj)) {
      if (obj[key] !== undefined) out[key] = obj[key];
    }
    return out;
  }

  function windowId(opts, fallback) {
    const id = opts?.windowId !== undefined ? opts.windowId : opts?.window_id;
    if (id === undefined) return fallback;
    if (typeof id !== 'string' || !id.trim()) throw new TypeError('windowId must be a non-empty string');
    return id;
  }

  function searchInfo(snap) {
    const status = snap.ax_status || (snap.tree_truncated ? 'truncated' : snap.element_count ? 'ok' : 'unavailable');
    return compact({ status, complete: status === 'ok', scanned: snap.element_count,
      tree_truncated: !!snap.tree_truncated, notes: snap.notes || [], hint: snap.ax_hint,
      pid: snap.pid, window_id: snap.window_id, profile: snap.profile });
  }

  function searchResult(snap, query) {
    let matches = snap.matches;
    if (!Array.isArray(matches)) {
      // Older desktop helpers expose only the password-safe rendered lines.
      matches = [];
      for (const raw of (snap.rendered_tree || '').split('\n')) {
        const line = raw.trim();
        const m = line.match(/^\[(\d+)\]\s+(\S+)/);
        if (m && line.toLowerCase().includes(query)) matches.push({index: Number(m[1]), role: m[2], line});
      }
    }
    return {...searchInfo(snap), matches};
  }

  function waitOptions(opts) {
    const {timeoutMs = 5000, intervalMs = 150} = opts;
    for (const [key, value, min, max] of [['timeoutMs', timeoutMs, 1, 120000], ['intervalMs', intervalMs, 50, 5000]]) {
      if (!Number.isInteger(value) || value < min || value > max) {
        const received = typeof value === 'number' ? `${value} ms` : typeof value;
        throw RangeError(`waitForAX ${key}: received ${received}; expected an integer in ${min}..${max} ms`);
      }
    }
    return {timeoutMs, intervalMs};
  }

  function bindApp(appName, defaultWindowId) {
    const resolveWid = (opts) => windowId(opts, defaultWindowId);
    let screenshot;
    return Object.freeze({
      app: appName,
      windowId: defaultWindowId || null,
      getByRole(role, opts) { return finders(this).getByRole(role, opts); },
      getByLabel(text, opts) { return finders(this).getByLabel(text, opts); },
      getByText(text, opts) { return finders(this).getByText(text, opts); },
      async goto(url, opts) { return await openPage(this, url, opts); },
      async readPage(opts) { return await readPage(this, opts); },
      async url(opts) { return await pageUrl(this, opts); },
      async waitForURL(url, opts) { return await waitForUrl(this, url, opts); },
      async listWindows() {
        return await call('list_windows', { app: appName });
      },
      async activateWindow() {
        if (!defaultWindowId) throw TypeError('activateWindow requires a bound windowId');
        screenshot = undefined;
        return await call('activate_window', { app: appName, window_id: defaultWindowId });
      },
      async fitWindow() {
        if (!defaultWindowId) throw TypeError('fitWindow requires a bound windowId');
        screenshot = undefined;
        return await call('fit_window', { app: appName, window_id: defaultWindowId });
      },
      async getState(opts = {}) {
        const state = await call('get_app_state', compact({
          app: appName,
          window_id: resolveWid(opts),
          include_ax: opts.includeAX !== undefined ? opts.includeAX : (opts.include_ax !== undefined ? opts.include_ax : true),
          include_screenshot: opts.includeScreenshot !== undefined ? opts.includeScreenshot : (opts.include_screenshot !== undefined ? opts.include_screenshot : true),
          disable_diffing: opts.disableDiffing !== undefined ? opts.disableDiffing : opts.disable_diffing,
          max_tree_nodes: opts.maxTreeNodes || opts.max_tree_nodes,
          max_tree_depth: opts.maxTreeDepth || opts.max_tree_depth,
          text_limit: opts.textLimit || opts.text_limit,
          element_query: opts.elementQuery,
          fallback_screenshot: opts.fallbackScreenshot,
          profile: opts.profile === true ? true : undefined,
          settle: opts.settle === true ? true : undefined,
          change_ms: opts.changeMs,
          timeout_ms: opts.timeoutMs,
          keep: opts.keep === true ? true : undefined,
        }));
        if (state.ax_hint) baseWrite(state.ax_hint);
        if (state.has_screenshot && state.screenshot_size) {
          screenshot = { pid: state.pid, id: state.window_id,
            bounds: { ...state.window_bounds }, size: { ...state.screenshot_size } };
        }
        return state;
      },
      async getAXState(opts = {}) {
        return await this.getState({ ...opts, includeAX: true, includeScreenshot: false });
      },
      async diagnostics(opts = {}) {
        const snap = await this.getAXState({...opts, fallbackScreenshot: false});
        return {...searchInfo(snap), ax_ready: snap.element_count > 0};
      },
      async getAXTree(opts = {}, waiting = false) {
        const tree = await call('get_app_state', compact({
          app: appName, window_id: resolveWid(opts), structured: true,
          include_ax: true, include_screenshot: false, disable_diffing: true,
          max_tree_nodes: opts.maxTreeNodes, max_tree_depth: opts.maxTreeDepth,
          text_limit: opts.textLimit,
          ax_timeout_ms: opts.timeoutMs, ax_wait: waiting || undefined,
        }));
        if (!Array.isArray(tree.nodes) || !tree.nodes.length || tree.tree_truncated ||
            tree.nodes.length !== tree.element_count) throw Error('Incomplete structured AX tree');
        return tree;
      },
      async waitForAX(predicate, opts = {}) {
        const {timeoutMs, intervalMs} = waitOptions(opts);
        if (typeof predicate !== 'function') throw TypeError('waitForAX requires a predicate function');
        const deadline = Date.now() + timeoutMs;
        let identity;
        while (Date.now() < deadline) {
          const tree = await this.getAXTree({...opts, timeoutMs: Math.max(1, deadline - Date.now())}, true);
          const current = JSON.stringify([tree.pid, tree.window_id, tree.nodes[0].id]);
          if (identity && current !== identity) throw Error('AX window changed while waiting');
          identity = current;
          if (Date.now() >= deadline) break;
          const match = await predicate(tree);
          const remaining = deadline - Date.now();
          if (remaining <= 0) break;
          if (match === true) return tree;
          await call('__sleep', { ms: Math.min(intervalMs, remaining) });
        }
        throw Error('AX wait timed out');
      },
      async getScreenshot(opts = {}) {
        const state = await this.getState({ ...opts, includeAX: opts.includeAX === true, includeScreenshot: true });
        if (!state.has_screenshot) {
          screenshot = undefined;
          const reason = state.notes?.find(n => /^screenshot (unavailable|omitted):/.test(n));
          baseWrite((reason || 'screenshot unavailable: desktop helper returned no image').replace(/[\r\n]+/g, ' '));
        }
        return state;
      },
      async getAXStateAndScreenshot(opts = {}) {
        return await this.getScreenshot({ ...opts, includeAX: true });
      },
      async findElementsDetailed(query, opts = {}) {
        const q = String(query || '').trim().toLowerCase();
        const snap = await this.getAXState({ ...opts, disableDiffing: true, elementQuery: q,
          fallbackScreenshot: opts.fallbackScreenshot === true });
        const result = searchResult(snap, q);
        if (opts.strict && !result.complete) throw Error(result.hint || `Incomplete AX search: ${result.status} (${result.scanned} controls)`);
        return result;
      },
      async findElements(query, opts = {}) {
        const result = await this.findElementsDetailed(query, opts);
        if (!result.complete && !result.hint) baseWrite(
          `Incomplete AX search: ${result.status} (${result.scanned} controls); check app.diagnostics()`);
        return result.matches;
      },
      async snapshot(opts = {}) {
        const {matches, ...info} = await this.findElementsDetailed('', opts);
        const lines = matches.map(m => m.line.toLowerCase());
        return Object.freeze({...info, find(query) {
          const q = String(query || '').trim().toLowerCase();
          return matches.filter((_, i) => lines[i].includes(q));
        }});
      },
      async findMany(queries, opts = {}) {
        if (!Array.isArray(queries) || !queries.length || !queries.every(q => typeof q === 'string' && q.trim()))
          throw TypeError('findMany requires a nonempty array of nonempty strings');
        const {find, ...info} = await this.snapshot(opts);
        return {...info, results: queries.map(query => ({query, matches: find(query)}))};
      },
      async clickAndWait({target, expect, ...opts}) {
        // Only act on a unique, exact, enabled primary action in a complete tree.
        waitOptions(opts);
        for (const item of [target, expect]) {
          if (typeof item?.name !== 'string' || !item.name.trim() || typeof item.role !== 'string' || !item.role.trim())
            throw TypeError('clickAndWait requires target and expect with exact name and role');
        }
        const is = item => n => n.name === item.name && n.role === item.role && !n.text_truncated && !n.is_password;
        const before = await this.getAXTree({...opts, textLimit: 'max'});
        const hits = before.nodes.filter(is(target));
        if (hits.length !== 1 || !hits[0].enabled || !hits[0].primary_action || before.nodes.some(is(expect)))
          return {delivered:false, verified:false, candidates:hits.length, reason:'precondition_failed'};
        const windowId = before.window_id;
        const action = await this.click(hits[0].index, {windowId});
        if (!action.delivered) return {delivered:false, verified:false, reason:'not_delivered'};
        try {
          await this.waitForAX(tree => {
            if (tree.pid !== before.pid || tree.window_id !== windowId || tree.nodes[0].id !== before.nodes[0].id)
              throw Error('AX window changed after click');
            return tree.nodes.some(is(expect));
          }, {...opts, windowId, textLimit:'max'});
          return {delivered:true, verified:true};
        } catch (err) {
          return {delivered:true, verified:false, reason:String(err)};
        }
      },
      async click(target, opts = {}) {
        const payload = compact({
          app: appName,
          window_id: resolveWid(opts),
          button: opts.button || 'left',
          click_count: opts.clickCount || opts.click_count || 1,
        });
        if (typeof target === 'number') {
          payload.element_index = target;
        } else if (Array.isArray(target) && target.length >= 2) {
          payload.x = target[0];
          payload.y = target[1];
        } else if (target && typeof target === 'object') {
          if (target.element_index !== undefined) payload.element_index = target.element_index;
          if (target.x !== undefined) payload.x = target.x;
          if (target.y !== undefined) payload.y = target.y;
        }
        return await call('click', payload);
      },
      async clickScreenshot([x, y], opts = {}) {
        const shot = screenshot;
        if (!shot) throw new Error('Call getScreenshot() on this app before clickScreenshot()');
        const { id, pid, bounds, size } = shot;
        const { width, height } = opts.width === undefined && opts.height === undefined ? size : opts;
        // A resized full-window preview may differ by one pixel due to rounding.
        if (![width, height].every(v => Number.isSafeInteger(v) && v > 0) ||
            Math.abs(width * size.height - height * size.width) > Math.max(size.width, size.height, width, height)) {
          throw new RangeError('Use the width and height of the full, uncropped screenshot');
        }
        if (![x, y].every(Number.isSafeInteger) || x < 0 || y < 0 || x >= width || y >= height) {
          throw new RangeError('Point must be an integer pixel inside the screenshot');
        }
        // The image only maps points to the window, so it serves any number of
        // clicks while the window itself stays the same.
        const { windows } = await this.listWindows();
        const win = windows.find(w => w.window_id === id && w.pid === pid);
        if (!win || win.minimized || windowId(opts, id) !== id || bounds.width <= 0 || bounds.height <= 0 ||
            ['x','y','width','height'].some(k => win.bounds[k] !== bounds[k])) {
          throw new Error('Screenshot window changed; refresh getScreenshot() before clicking');
        }
        return await this.click([Math.floor(x * bounds.width / width), Math.floor(y * bounds.height / height)],
                                { ...opts, windowId: id });
      },
      async performSecondaryAction(elementIndex, action, opts = {}) {
        return await call('perform_secondary_action', compact({
          app: appName,
          window_id: resolveWid(opts),
          element_index: elementIndex,
          action,
        }));
      },
      async scroll(direction, opts = {}) {
        return await call('scroll', compact({
          app: appName,
          window_id: resolveWid(opts),
          direction,
          pages: opts.pages !== undefined ? opts.pages : 1.0,
          element_index: opts.elementIndex !== undefined ? opts.elementIndex : opts.element_index,
          x: opts.x,
          y: opts.y,
        }));
      },
      async drag(fromX, fromY, toX, toY, opts = {}) {
        return await call('drag', compact({
          app: appName,
          window_id: resolveWid(opts),
          from_x: fromX,
          from_y: fromY,
          to_x: toX,
          to_y: toY,
        }));
      },
      async typeText(text, opts = {}) {
        text = String(text);
        // Line breaks must press Enter here. `keys` comes from fill, which tried the drop.
        if (!opts.keys && text.length >= LONG_TEXT && !/[\r\n]/.test(text)
          && await dropIntoFocus(this, text, compact({ windowId: resolveWid(opts) })))
          return { delivered: true, summary: `inserted ${text.length} characters at once and verified the field` };
        return await call('type_text', compact({
          app: appName,
          window_id: resolveWid(opts),
          text,
        }));
      },
      async pressKey(key, opts = {}) {
        return await call('press_key', compact({
          app: appName,
          window_id: resolveWid(opts),
          key: String(key),
        }));
      },
      async setValue(elementIndex, value, opts = {}) {
        return await call('set_value', compact({
          app: appName,
          window_id: resolveWid(opts),
          element_index: elementIndex,
          value: String(value),
        }));
      },
      async insertText(elementIndex, value, opts = {}) {
        if (typeof value !== 'string') throw new TypeError('insertText requires a string');
        return await call('insert_text', compact({
          app: appName,
          window_id: resolveWid(opts),
          element_index: elementIndex,
          value,
        }));
      },
      async pasteText(elementIndex, value, opts = {}) {
        if (typeof value !== 'string') throw new TypeError('pasteText requires a string');
        return await call('paste_text', compact({
          app: appName,
          window_id: resolveWid(opts),
          element_index: elementIndex,
          value,
        }));
      },
      async waitForSettledState(opts = {}) {
        return await call('wait_for_settled_state', compact({
          app: appName,
          window_id: resolveWid(opts),
          settle_ms: opts.settleMs || opts.settle_ms || 150,
          timeout_ms: opts.timeoutMs || opts.timeout_ms || 2000,
        }));
      },
    });
  }

  globalThis.nodeRepl = Object.freeze({
    write: baseWrite,
    emitImage,
  });

  globalThis.setTimeout = function setTimeout(fn, ms = 0, ...args) {
    call('__sleep', { ms: Number(ms) || 0 }).then(() => {
      if (typeof fn === 'function') fn(...args);
    });
    return 0;
  };

  globalThis.cua = Object.freeze({
    async sleep(ms = 0) {
      return await call('__sleep', { ms: Number(ms) || 0 });
    },
    async diagnostics() {
      return await call('diagnostics', {});
    },
    async requestPermission(kind = 'accessibility') {
      return await call('request_permission', { kind });
    },
    async listApps() {
      return await call('list_apps', {});
    },
    async listWindows(app) {
      return await call('list_windows', { app });
    },
    // Chrome with a persistent profile shared with the Browser tool.
    async openBrowser(opts = {}) {
      const { profile, url, timeoutMs, restart } = opts;
      if (restart !== undefined && typeof restart !== 'boolean') throw new TypeError('restart must be a boolean');
      if (profile !== undefined && typeof profile !== 'string') throw new TypeError('profile must be a string');
      if (url !== undefined) checkUrl(url);
      const found = await call('__open_browser', compact({ profile, restart }));
      const app = await globalThis.cua.getApp(String(found.pid), { windowId: found.window_id });
      if (url !== undefined) await app.goto(url, compact({ timeoutMs }));
      return app;
    },
    async getApp(app, opts = {}) {
      let appName = app;
      let mergedOpts = opts && typeof opts === 'object' ? { ...opts } : {};
      if (app && typeof app === 'object') {
        appName = app.name || app.app;
        mergedOpts = { ...app, ...mergedOpts };
      }
      if (typeof appName !== 'string' || !appName.trim()) {
        throw new TypeError('cua.getApp(name, opts?) requires a non-empty app name string');
      }
      await call('__assert_app_allowed', { app: appName });
      const handle = bindApp(appName, windowId(mergedOpts));
      if (mergedOpts.initialState === true) {
        await handle.getAXState(mergedOpts);
      }
      return handle;
    },
    async waitForSettledState(app, opts = {}) {
      return await call('wait_for_settled_state', compact({
        app,
        window_id: windowId(opts),
        settle_ms: opts.settleMs || opts.settle_ms || 150,
        timeout_ms: opts.timeoutMs || opts.timeout_ms || 2000,
      }));
    },
    async createDesktop(name) {
      return await call('create_desktop', compact({ name }));
    },
    async launchInDesktop(command, args = []) {
      return await call('launch_in_desktop', compact({ command, args }));
    },
    async closeDesktop(opts = {}) {
      return await call('close_desktop', compact({
        terminate_processes: opts.terminateProcesses !== undefined ? opts.terminateProcesses : opts.terminate_processes,
      }));
    },
  });
})();
"#);

/// How long an action may take to show its first visible effect, and how long a
/// screen may keep moving, before a settled screenshot is returned anyway.
const SETTLE_CHANGE_MS: u64 = 300;
const SETTLE_TIMEOUT_MS: u64 = 2_000;
const NO_CONTROLS_NOTE: &str = "This window exposes no controls, so a screenshot is attached. Continue here with app.clickScreenshot([x,y]).";

fn chromium_needs_ax(state: &Value) -> bool {
    state["ax_status"] == "no_controls"
        && state["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().any(|n| n == CHROMIUM_AX_HINT))
}
/// Extra screenshots (`keep: true`) attached besides the latest one.
const MAX_KEPT_SCREENSHOTS: usize = 5;

/// Screenshots of the running call, and the last frame seen by any call.
#[derive(Default)]
struct Screenshots {
    latest: Option<ScreenshotPayload>,
    kept: Vec<ScreenshotPayload>,
    last_frame: Option<(Value, Vec<u8>)>,
    /// Window arguments of the last input that nothing has looked at since.
    unseen_input: Option<Value>,
}

impl Screenshots {
    fn start_call(&mut self) {
        self.latest = None;
        self.kept.clear();
        self.unseen_input = None;
    }

    fn attach(&mut self, shot: ScreenshotPayload, keep: bool) {
        if keep && self.kept.len() < MAX_KEPT_SCREENSHOTS {
            self.latest = None;
            self.kept.push(shot);
        } else {
            self.latest = Some(shot);
        }
    }
}

/// Optional fields that are absent carry nothing for the script or the model.
fn without_nulls(value: Value) -> Value {
    match value {
        Value::Object(map) => map
            .into_iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k, without_nulls(v)))
            .collect(),
        Value::Array(items) => items.into_iter().map(without_nulls).collect(),
        other => other,
    }
}

/// Tools that can change what the window shows.
const INPUT_TOOLS: [&str; 11] = [
    "open_url",
    "activate_window",
    "click",
    "perform_secondary_action",
    "scroll",
    "drag",
    "type_text",
    "press_key",
    "set_value",
    "insert_text",
    "paste_text",
];
/// Longest list of control changes reported after the last input of a call.
const MAX_AFTER_INPUT_CHARS: usize = 4_000;

/// Set by a Vault fill until the model looks at a window again: the value may
/// still be readable on screen, so nothing is captured on its own meanwhile.
static VAULT_FILLED: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
struct CuaToolHandler {
    session: Arc<CuaSession>,
    /// The window opened in the user's own Chrome.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    system_window: Arc<Mutex<Option<String>>>,
    screenshots: Arc<Mutex<Screenshots>>,
}

impl CuaToolHandler {
    /// Starts or finds the Chrome of a shared profile and waits for its window.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn open_browser(&self, args: &Value) -> Result<Value> {
        let root = crate::runtime::resolve_default_data_dir()?;
        let profile = match args["profile"].as_str() {
            Some(name) => name.to_owned(),
            None => browser::configured_profile(&root)?.unwrap_or_else(|| "default".into()),
        };
        let profiles = browser_use_rs::session::shared_profiles_dir()
            .ok_or_else(|| anyhow!("No home for browser profiles"))?;
        #[cfg(target_os = "linux")]
        let display = {
            let state = self.session.dispatch_tool("diagnostics", &json!({})).await?;
            state.value["display"]
                .as_str()
                .filter(|_| state.value["x11_ready"] == true)
                .ok_or_else(|| anyhow!("openBrowser needs a ready X11 display; check cua.diagnostics()"))?
                .to_owned()
        };
        // macOS has one desktop, which Chrome joins by itself.
        #[cfg(target_os = "macos")]
        let display = String::new();
        let restart = args["restart"] == true;
        if restart && (profile != browser::SYSTEM || cfg!(not(target_os = "linux"))) {
            return Err(anyhow!("restart is only for profile 'system', the user's everyday Chrome, on Linux X11"));
        }
        if profile == browser::SYSTEM {
            #[cfg(target_os = "linux")]
            if restart {
                self.restart_system_browser(&display).await?;
            }
            return self.open_system_browser(&display).await;
        }
        let name = profile.clone();
        let (pid, running) =
            tokio::task::spawn_blocking(move || browser::open(&profiles, &name, &display)).await??;
        let start = tokio::time::Instant::now();
        loop {
            let windows = self.session.list_windows(&pid.to_string()).await.unwrap_or_default();
            if let Some(window) = windows.iter().find(|w| w.focused).or(windows.first()) {
                return Ok(json!({"pid":pid, "window_id":window.window_id, "profile":profile, "already_running":running}));
            }
            if start.elapsed() > Duration::from_secs(20) {
                return Err(anyhow!("Chrome (process {pid}) with the profile {profile} shows no window on this display"));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Starts the user's Chrome again with readable pages and waits for its tabs.
    #[cfg(target_os = "linux")]
    async fn restart_system_browser(&self, display: &str) -> Result<()> {
        let (executable, dir) = browser::system_profile()?;
        let windows = async |pid: u32| self.session.list_windows(&pid.to_string()).await.unwrap_or_default().len();
        let Some(pid) = browser_use_rs::chrome::profile_owner(&dir) else {
            return Ok(()); // It is not running, so it starts with readable pages.
        };
        let count = windows(pid).await;
        if count == 0 {
            return Err(anyhow!("The user's Chrome shows no window on {display}; nothing was closed"));
        }
        let (shown, at) = (display.to_owned(), dir.clone());
        tokio::task::spawn_blocking(move || browser::restart_system(&executable, &at, pid, &shown)).await??;
        let start = tokio::time::Instant::now();
        loop {
            let open = match browser_use_rs::chrome::profile_owner(&dir) {
                Some(pid) => windows(pid).await,
                None => 0,
            };
            let waited = start.elapsed();
            // A window without tabs to restore may not come back.
            if open >= count || open > 0 && waited > Duration::from_secs(6) {
                return Ok(());
            }
            if waited > Duration::from_secs(20) {
                return Err(anyhow!("Chrome was started again but shows no window yet; it may wait behind a system dialog such as the keyring. Tell the user"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The user's everyday Chrome, in a window of its own, so that no page the
    /// user has open is replaced. Later calls find that window again.
    #[cfg(target_os = "linux")]
    async fn open_system_browser(&self, display: &str) -> Result<Value> {
        let start = tokio::time::Instant::now();
        let windows = async |pid: u32| self.session.list_windows(&pid.to_string()).await.unwrap_or_default();
        let (executable, dir) = browser::system_profile()?;
        let running = browser_use_rs::chrome::profile_owner(&dir);
        let before = match running {
            Some(pid) => windows(pid).await,
            None => Vec::new(),
        };
        let known = self.system_window.lock().unwrap().clone();
        if let Some(window) = before.iter().find(|w| Some(&w.window_id) == known.as_ref()) {
            return Ok(json!({"pid":window.pid, "window_id":window.window_id, "profile":browser::SYSTEM, "already_running":true}));
        }
        browser::open_system_window(&executable, display)?;
        while start.elapsed() < Duration::from_secs(20) {
            if let Some(pid) = browser_use_rs::chrome::profile_owner(&dir) {
                let now = windows(pid).await;
                let new = now.iter().filter(|w| !before.iter().any(|b| b.window_id == w.window_id));
                if let Some(window) = new.max_by_key(|w| w.focused) {
                    *self.system_window.lock().unwrap() = Some(window.window_id.clone());
                    return Ok(json!({"pid":pid, "window_id":window.window_id, "profile":browser::SYSTEM, "already_running":running.is_some()}));
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(anyhow!("The user's Chrome opened no new window on {display}; it may be running on another display"))
    }

    /// As on Linux. A running Chrome opens the window by itself, so the window
    /// in front keeps the keyboard.
    #[cfg(target_os = "macos")]
    async fn open_system_browser(&self, _: &str) -> Result<Value> {
        let (executable, dir) = browser::system_profile()?;
        let known = self.system_window.lock().unwrap().clone();
        let running = browser_use_rs::chrome::profile_owner(&dir);
        let id = if let Some(pid) = running {
            let windows = self.session.list_windows(&pid.to_string()).await?;
            match known.filter(|id| windows.iter().any(|w| &w.window_id == id)) {
                Some(id) => id,
                None => {
                    let args = json!({"app":pid.to_string(), "url":"about:blank"});
                    let opened = self.session.dispatch_tool("open_url", &args).await?;
                    opened.value["window_id"].as_str().context("no window id")?.to_owned()
                }
            }
        } else {
            tokio::task::spawn_blocking(move || browser::open_system_window(&executable)).await??;
            let start = tokio::time::Instant::now();
            loop {
                if let Some(pid) = browser_use_rs::chrome::profile_owner(&dir) {
                    let windows = self.session.list_windows(&pid.to_string()).await.unwrap_or_default();
                    if let Some(window) = windows.first() {
                        break window.window_id.clone();
                    }
                }
                if start.elapsed() > Duration::from_secs(20) {
                    return Err(anyhow!("The user's Chrome opened no window; check that someone is logged in at the Mac"));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        *self.system_window.lock().unwrap() = Some(id.clone());
        let pid = browser_use_rs::chrome::profile_owner(&dir).context("Chrome has just ended")?;
        Ok(json!({"pid":pid, "window_id":id, "profile":browser::SYSTEM, "already_running":running.is_some()}))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    async fn open_browser(&self, _: &Value) -> Result<Value> {
        Err(anyhow!("openBrowser is available on Linux X11 and macOS only"))
    }

    /// Observe once, or with `settle` until the window has reacted and stopped
    /// changing. Works with any desktop helper: only plain captures are sent.
    async fn observe(&self, mut args: Value) -> deepseek_code_computer_use::CuaResult<Value> {
        let start = tokio::time::Instant::now();
        let mut take = |key: &str| args.as_object_mut().and_then(|map| map.remove(key));
        let profile = take("profile") == Some(Value::Bool(true));
        let fallback = take("fallback_screenshot") != Some(Value::Bool(false));
        let settle = take("settle") == Some(Value::Bool(true));
        let keep = take("keep") == Some(Value::Bool(true));
        let change = take("change_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(SETTLE_CHANGE_MS);
        let timeout = take("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(SETTLE_TIMEOUT_MS);
        let mut still = None;
        let mut captures = u32::from(args["include_screenshot"] == true);
        let res = if settle && args["include_screenshot"] == true {
            let mut frame_args = args.clone();
            frame_args["include_ax"] = json!(false);
            let (last, stopped, count) = self
                .wait_for_still_frame(
                    &frame_args,
                    Duration::from_millis(change.min(30_000)),
                    Duration::from_millis(timeout.min(30_000)),
                )
                .await?;
            still = Some(stopped);
            captures = count;
            if args["include_ax"] == true {
                // Return exactly the frame we tested, not an untested third capture.
                let mut ax_args = args.clone();
                ax_args["include_screenshot"] = json!(false);
                ax_args["window_id"] = last.value["window_id"].clone();
                let mut ax = self
                    .session
                    .dispatch_tool("get_app_state", &ax_args)
                    .await?;
                Self::check_window(&last.value, &ax.value)?;
                ax.screenshot = last.screenshot;
                ax.value["include_screenshot"] = json!(true);
                ax.value["has_screenshot"] = json!(ax.screenshot.is_some());
                if let (Some(notes), Some(extra)) = (
                    ax.value["notes"].as_array_mut(),
                    last.value["notes"].as_array(),
                ) {
                    notes.extend(extra.iter().cloned());
                }
                ax
            } else {
                last
            }
        } else {
            self.session.dispatch_tool("get_app_state", &args).await?
        };
        let mut value = res.value;
        let mut screenshot = res.screenshot;
        let chromium = chromium_needs_ax(&value);
        if chromium {
            value["ax_hint"] = json!(CHROMIUM_AX_HINT);
        }
        if fallback
            && args["include_ax"] == true
            && args["include_screenshot"] != true
            && args["structured"] != true
            && value["element_count"] == 0
            && screenshot.is_none()
        {
            // Without controls the next step needs pixels; do not cost a round trip.
            args["include_ax"] = json!(false);
            args["include_screenshot"] = json!(true);
            args["window_id"] = value["window_id"].clone();
            captures += 1;
            let shot = self.session.dispatch_tool("get_app_state", &args).await;
            if let Some(shot) = shot
                .ok()
                .filter(|res| Self::check_window(&value, &res.value).is_ok())
                .and_then(|res| res.screenshot)
            {
                value["has_screenshot"] = json!(true);
                if let Some(notes) = value["notes"].as_array_mut() {
                    if !chromium {
                        notes.push(json!(NO_CONTROLS_NOTE));
                    }
                }
                screenshot = Some(shot);
            }
        }
        if let Some(still) = still {
            value["settled"] = json!(still);
        }
        if let Some(shot) = screenshot {
            // Points come from the image the model sees, not the saved original.
            let (width, height) =
                crate::native_engine::image_context::seen_size(shot.width, shot.height);
            value["screenshot_size"] = json!({ "width": width, "height": height });
            let mut shots = self.screenshots.lock().unwrap();
            shots.last_frame = Some((value["window_id"].clone(), shot.png_bytes.clone()));
            shots.attach(shot, keep);
        }
        if profile {
            value["profile"] = json!({"total_ms":start.elapsed().as_millis(),
                "screenshots":captures, "nodes_scanned":value["element_count"]});
        }
        Ok(value)
    }

    fn check_window(first: &Value, next: &Value) -> deepseek_code_computer_use::CuaResult<()> {
        if ["pid", "window_id", "window_bounds", "window_title"]
            .iter()
            .any(|&key| first[key].is_null() || first[key] != next[key])
        {
            return Err(deepseek_code_computer_use::CuaError::StaleElement(
                "window changed between observations; refresh the target".into(),
            ));
        }
        Ok(())
    }

    async fn observation_failure(
        &self,
        args: &Value,
        err: deepseek_code_computer_use::CuaError,
    ) -> String {
        use deepseek_code_computer_use::CuaError;
        // A title may change after input. Verify absence by PID and exact
        // bound window, not by the original title or by the error alone.
        let disappeared = matches!(&err, CuaError::NotFound(_))
            || matches!(&err, CuaError::Platform(s) if s.starts_with("X11:") && s.contains("error_kind: Window"));
        let id = args["window_id"].as_str().unwrap_or_default();
        let pid = id.split('/').nth(1).filter(|s| s.parse::<u32>().is_ok());
        if let (true, Some(pid)) = (disappeared && id.starts_with(':'), pid) {
            let check = self.session.list_windows(pid);
            if matches!(tokio::time::timeout(Duration::from_millis(500), check).await,
                Ok(Ok(windows)) if !windows.iter().any(|w| w.window_id == id))
            {
                return "[Window after the last input: window_closed]".into();
            }
        }
        format!("[After the last input: {err}]")
    }

    /// Look at the window after the last input of a call, unless the script did
    /// so itself: changed controls as text, or the path of a saved screenshot
    /// for a window without controls. The image itself is never attached.
    async fn after_input(&self) -> Option<String> {
        let target = self.screenshots.lock().unwrap().unseen_input.take()?;
        if VAULT_FILLED.load(Ordering::Relaxed) {
            return None;
        }
        let mut args = target;
        if let Some(note) = args["menu_note"].as_str() {
            return Some(note.to_owned());
        }
        args["include_ax"] = json!(true);
        args["include_screenshot"] = json!(false);
        let start = tokio::time::Instant::now();
        let chromium = loop {
            let tree = self.session.dispatch_tool("get_app_state", &args);
            let res = match tokio::time::timeout_at(start + Duration::from_secs(4), tree).await {
                Ok(Ok(res)) => res,
                Ok(Err(err)) => return Some(self.observation_failure(&args, err).await),
                Err(_) => return Some("[After the last input: AX observation timed out]".into()),
            };
            args["window_id"] = res.value["window_id"].clone();
            if res.value["element_count"].as_u64().unwrap_or(0) == 0 {
                break chromium_needs_ax(&res.value);
            }
            let tree = res.value["rendered_tree"].as_str()?;
            if tree == "(no accessibility tree changes)"
                && start.elapsed() < Duration::from_millis(SETTLE_CHANGE_MS)
            {
                tokio::time::sleep(Duration::from_millis(60)).await;
                continue;
            }
            return Some(if tree.chars().count() <= MAX_AFTER_INPUT_CHARS {
                format!(
                    "[Window after the last input: Controls:]\n{}",
                    tree.trim_end()
                )
            } else {
                "[Window after the last input: Many controls changed; use readPage() in a browser, else findMany or getAXState.]"
                    .into()
            });
        };
        let before = self.screenshots.lock().unwrap().last_frame.clone();
        args["include_ax"] = json!(false);
        args["include_screenshot"] = json!(true);
        let frame = self
            .wait_for_still_frame(
                &args,
                Duration::from_millis(SETTLE_CHANGE_MS),
                Duration::from_millis(SETTLE_TIMEOUT_MS),
            )
            .await;
        let (shot, moving) = match frame {
            Ok((res, still, _)) => {
                args["window_id"] = res.value["window_id"].clone();
                (res.screenshot, !still)
            }
            Err(deepseek_code_computer_use::CuaError::PermissionDenied(_)) => (None, false),
            Err(err) => return Some(self.observation_failure(&args, err).await),
        };
        let changed = match (&shot, &before) {
            (Some(shot), Some((window, png))) if *window == args["window_id"] => {
                Some(*png != shot.png_bytes)
            }
            _ => None,
        };
        let state = match (changed, moving) {
            (_, true) => "still changing",
            (Some(true), _) => "changed",
            (Some(false), _) => "no visible change",
            (None, _) => "settled",
        };
        let Some((path, _)) = shot.as_ref().and_then(|s| save_screenshot(s).ok()) else {
            return chromium.then(|| format!("[Window after the last input: {CHROMIUM_AX_HINT}]"));
        };
        let hint = if chromium {
            CHROMIUM_AX_HINT
        } else {
            "Read it only if you need to see it."
        };
        let report = format!("[Window after the last input: {state}. Screenshot saved, not attached: {path}. {hint}]");
        if let Some(shot) = shot {
            self.screenshots.lock().unwrap().last_frame =
                Some((args["window_id"].clone(), shot.png_bytes));
        }
        Some(report)
    }

    /// The frame must differ from the last one shown, unless nothing changes for
    /// `change`, and then repeat once. A busy screen is returned at `timeout`.
    async fn wait_for_still_frame(
        &self,
        args: &Value,
        change: Duration,
        timeout: Duration,
    ) -> deepseek_code_computer_use::CuaResult<(ToolDispatchResult, bool, u32)> {
        let start = tokio::time::Instant::now();
        let before = self.screenshots.lock().unwrap().last_frame.clone();
        let mut previous: Option<Vec<u8>> = None;
        let mut count = 0;
        let mut args = args.clone();
        loop {
            let result = self.session.dispatch_tool("get_app_state", &args).await;
            count += 1;
            let stale = match &result {
                Ok(res) => {
                    args["window_id"] = res.value["window_id"].clone();
                    res.screenshot.is_none()
                        && res.value["notes"].as_array().is_some_and(|notes| {
                            notes.iter().any(|n| {
                                n == deepseek_code_computer_use::contract::STALE_SCREENSHOT
                            })
                        })
                }
                Err(err) => matches!(err, deepseek_code_computer_use::CuaError::StaleElement(_)),
            };
            if stale && start.elapsed() + Duration::from_millis(50) < timeout {
                previous = None;
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            let mut res = result?;
            let Some(shot) = &res.screenshot else {
                return Ok((res, false, count));
            };
            let reacted = before.as_ref().is_none_or(|(window, png)| {
                *window != res.value["window_id"] || *png != shot.png_bytes
            });
            let still = previous.as_ref() == Some(&shot.png_bytes);
            if still && (reacted || start.elapsed() >= change) {
                return Ok((res, true, count));
            }
            if start.elapsed() >= timeout {
                return Ok((res, false, count));
            }
            previous = res.screenshot.take().map(|shot| shot.png_bytes);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[async_trait::async_trait]
impl ToolCallHandler for CuaToolHandler {
    async fn call(
        &self,
        request: ToolCallRequest,
        _cancellation: Cancellation,
    ) -> std::result::Result<Value, ToolCallError> {
        if request.name == "__sleep" {
            let ms = request
                .args
                .get("ms")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(30_000);
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            return Ok(json!({ "slept_ms": ms }));
        }

        if request.name == "__open_browser" {
            return self
                .open_browser(&request.args)
                .await
                .map_err(|e| ToolCallError::new("cua_error", format!("{e:#}")));
        }

        if request.name == "__assert_app_allowed" {
            let app = request
                .args
                .get("app")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if deepseek_code_computer_use::contract::is_denied_password_manager(app) {
                return Err(ToolCallError::new(
                    "safety_denied",
                    format!(
                        "safety denial: refusing to observe or interact with password manager '{app}'"
                    ),
                ));
            }
            return Ok(json!({ "allowed": true }));
        }

        if request.name == "__emit_image" {
            let b64 = request
                .args
                .get("base64")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolCallError::new("invalid_args", "base64 string required"))?;
            let mime = request
                .args
                .get("mime_type")
                .and_then(Value::as_str)
                .unwrap_or("image/png")
                .to_string();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| ToolCallError::new("invalid_args", format!("invalid base64: {e}")))?;
            let shot = ScreenshotPayload {
                png_bytes: bytes,
                width: 0,
                height: 0,
                mime_type: mime,
            };
            self.screenshots.lock().unwrap().attach(shot, false);
            return Ok(json!({ "emitted": true }));
        }

        let result = if request.name == "get_app_state" {
            self.screenshots.lock().unwrap().unseen_input = None;
            VAULT_FILLED.store(false, Ordering::Relaxed);
            let capture = request.args["include_screenshot"] == true;
            match self.observe(request.args).await {
                Err(err @ deepseek_code_computer_use::CuaError::StaleElement(_)) if capture => Ok(
                    json!({"has_screenshot":false, "notes":[format!("screenshot unavailable: {err}")]}),
                ),
                result => result,
            }
        } else {
            let res = self
                .session
                .dispatch_tool(&request.name, &request.args)
                .await;
            res.map(|res| {
                if INPUT_TOOLS.contains(&request.name.as_str()) && res.value["delivered"] == true {
                    let mut target = json!({ "app": request.args["app"] });
                    if res.value["note"].as_str().is_some_and(|s| s.starts_with("X11 menu open:")) {
                        target["menu_note"] = res.value["note"].clone();
                    }
                    if let Some(id) = request.args.get("window_id") {
                        target["window_id"] = id.clone();
                    }
                    self.screenshots.lock().unwrap().unseen_input = Some(target);
                }
                if let Some(shot) = res.screenshot {
                    self.screenshots.lock().unwrap().attach(shot, false);
                }
                res.value
            })
        };
        match result {
            Ok(value) => Ok(without_nulls(value)),
            Err(err) => {
                let msg = err.to_string();
                if matches!(err, deepseek_code_computer_use::CuaError::PermissionDenied(_))
                    && !msg.contains("dcl cua setup")
                {
                    Err(ToolCallError::new(
                        "permission_required",
                        format!("{msg}. Run `dcl cua setup` in a local terminal to authorize Computer Use."),
                    ))
                } else {
                    Err(ToolCallError::new("cua_error", msg))
                }
            }
        }
    }
}

/// Save a screenshot and return its path and media type.
fn save_screenshot(shot: &ScreenshotPayload) -> Result<(String, String)> {
    let directory = crate::data_layout::DataLayout::from_root(
        &crate::runtime::resolve_default_data_dir()?,
    )
    .screenshots();
    let b64 = base64::engine::general_purpose::STANDARD.encode(&shot.png_bytes);
    let (path, mime) = super::screenshot_file::save(&directory, &b64)?;
    Ok((path, mime.to_string()))
}

pub struct CuaReplRuntime {
    handler: CuaToolHandler,
    repl: ReplSession,
}

impl CuaReplRuntime {
    pub fn new(session: Arc<CuaSession>) -> Result<Self> {
        let handler = CuaToolHandler {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            system_window: Arc::default(),
            session,
            screenshots: Arc::default(),
        };
        let limits = ToolScriptLimits::default();
        let tools = Arc::new(handler.clone());
        let repl = ReplSession::new(tools, limits, Some(CUA_PRELUDE_JS.to_string()))
            .map_err(|e| anyhow!("failed to initialize CUA QuickJS REPL: {e}"))?;
        Ok(Self { handler, repl })
    }

    pub async fn eval(&self, code: &str, timeout_ms: Option<u64>) -> Result<Value> {
        self.handler.screenshots.lock().unwrap().start_call();
        let timeout = timeout_ms.map(Duration::from_millis);
        match self
            .repl
            .eval(code.to_string(), timeout, Cancellation::new())
            .await
        {
            Ok(outcome) => {
                let shots: Vec<ScreenshotPayload> = {
                    let mut shots = self.handler.screenshots.lock().unwrap();
                    let latest = shots.latest.take();
                    shots.kept.drain(..).chain(latest).collect()
                };
                let mut paths: Vec<String> = Vec::new();
                let mut mime_type: Option<String> = None;
                for shot in shots {
                    let (saved_path, saved_mime) = save_screenshot(&shot)?;
                    paths.push(saved_path);
                    mime_type = Some(saved_mime);
                }
                let mut result = json!({
                    "success": true,
                    "output": outcome.output,
                    "tool_calls": outcome.tool_calls,
                    "fresh_vm": outcome.fresh_vm,
                });
                if !outcome.value.is_null() {
                    result["value"] = outcome.value;
                }
                // The last path is the current screen; earlier ones were kept.
                if let Some(latest) = paths.pop() {
                    result["screenshot_path"] = json!(latest);
                    result["mime_type"] = json!(mime_type);
                    if !paths.is_empty() {
                        result["kept_screenshot_paths"] = json!(paths);
                    }
                }
                // A named type keeps the desktop futures out of the caller's `Send` check.
                let report: futures::future::BoxFuture<'_, Option<String>> =
                    Box::pin(self.handler.after_input());
                if let Some(report) = report.await {
                    result["after_input"] = json!(report);
                }
                Ok(result)
            }
            Err(err) => {
                use deepseek_code_toolscript::ToolScriptError;
                let mut error = err.to_string();
                if matches!(&err, ToolScriptError::Script { code: Some(code), .. } if code == "empty_exception")
                {
                    error.push_str(". Check the window read-only. If observations keep failing, use cua_js_reset, rebind with cua.getApp() and refresh the AX tree. Do not replay uncertain actions.");
                }
                Ok(json!({"success": false, "is_error": true, "error": error}))
            }
        }
    }

    pub async fn reset(&self) -> Result<Value> {
        *self.handler.screenshots.lock().unwrap() = Screenshots::default();
        self.handler.session.reset().await;
        self.repl
            .reset()
            .await
            .map_err(|e| anyhow!("failed to reset CUA REPL: {e}"))?;
        Ok(json!({
            "success": true,
            "message": "CUA QuickJS REPL and Accessibility snapshot cache reset."
        }))
    }
}

// Serialize selection, evaluation and screenshot collection. XIDs and AX indexes
// are display-local; never rebind a live VM or delegate it to another desktop.
#[cfg(target_os = "linux")]
static LINUX_REPL: tokio::sync::Mutex<Option<(Option<String>, CuaReplRuntime)>> =
    tokio::sync::Mutex::const_new(None);

#[cfg(not(target_os = "linux"))]
static GLOBAL_CUA_REPL: OnceCell<CuaReplRuntime> = OnceCell::new();

#[cfg(not(target_os = "linux"))]
fn global_runtime() -> Result<&'static CuaReplRuntime> {
    GLOBAL_CUA_REPL.get_or_try_init(|| {
        let session = Arc::new(deepseek_code_computer_use::new_session());
        CuaReplRuntime::new(session)
    })
}

/// Runs a `computer_control` action in the macOS desktop helper. `None` means
/// no helper is running, so this process may act itself.
#[cfg(target_os = "macos")]
pub(super) async fn global_control_via_helper(
    action: &crate::computer_control::ComputerAction,
    input: &Value,
) -> Result<Option<crate::computer_control::ComputerActionResult>> {
    use crate::computer_control::{ComputerActionResult, ComputerActionType, ComputerUseConfig};
    use deepseek_code_computer_use::{ipc, GLOBAL_CONTROL};

    if action.action_type == ComputerActionType::Wait {
        return Ok(None);
    }
    let started = std::time::Instant::now();
    let socket = ipc::default_socket_path();
    let Some(done) = ipc::try_dispatch_via_helper(&socket, GLOBAL_CONTROL, input).await else {
        return Ok(None);
    };
    let mut shot = done?.screenshot;
    let mut warning = None;
    let wants_screenshot = ComputerUseConfig::default()
        .require_screenshot_after
        .contains(&action.action_type);
    if shot.is_none() && wants_screenshot {
        let capture = json!({ "action_type": "Screenshot" });
        match ipc::try_dispatch_via_helper(&socket, GLOBAL_CONTROL, &capture).await {
            Some(Ok(res)) => shot = res.screenshot,
            Some(Err(error)) => warning = Some(error.to_string()),
            None => warning = Some("the Computer Use helper stopped".to_owned()),
        }
    }
    Ok(Some(ComputerActionResult {
        success: true,
        action: action.clone(),
        screenshot: shot
            .map(|shot| base64::engine::general_purpose::STANDARD.encode(shot.png_bytes)),
        error: warning.map(|error| {
            format!("Post-action screenshot failed: {error}. Verify the UI before retrying input.")
        }),
        duration_ms: started.elapsed().as_millis() as u64,
    }))
}

fn vault_target_schema() -> Value {
    if cfg!(target_os = "linux") {
        return json!({
            "type": "object",
            "description": "Only for cua.fillFromVault(). Copy window_id from listWindows. exe is the absolute path of the trusted program. Focus the field first.",
            "properties": {
                "app": {"type":"string"}, "pid": {"type":"integer","minimum":1},
                "window_id": {"type":"string"}, "exe": {"type":"string","pattern":"^/"}
            },
            "required": ["app", "pid", "window_id", "exe"],
            "additionalProperties": false
        });
    }
    json!({
        "type": "object",
        "description": "Only for cua.fillFromVault(). Verify app, remote destination and installed code hash independently; use the focused native secure field's AXIdentifier.",
        "properties": {
            "app": {"type":"string"}, "pid": {"type":"integer","minimum":1},
            "window_id": {"type":"string"}, "identifier": {"type":"string"},
            "cdhash": {"type":"string","pattern":"^[0-9a-f]{40}$"}
        },
        "required": ["app", "pid", "window_id", "identifier", "cdhash"],
        "additionalProperties": false
    })
}

pub fn definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            summary: Some("Run stateful JavaScript to observe and control desktop apps via native Accessibility Computer Use; use it before xdotool or screenshot commands".into()),
            name: CUA_JS_NAME.to_string(),
            description: "Run stateful JavaScript inside an embedded QuickJS REPL bound to native cross-platform Computer Use (`cua.*`). For reading and filling web pages on Linux this text is enough. Load the `computer-use` skill before other desktop work and before an action that may need the user's confirmation.\n\
Plain JavaScript (ES2020+, top-level await, JSON/Math/RegExp/data processing) also runs directly inside this isolated sandbox (no filesystem, network, or process access).\n\
Every call is a model round trip of several seconds, while one UI step takes well under a second. Put all steps you can already predict in one call, such as known clicks, typing and the check at the end; stop to look only when the next step depends on what appears.\n\
If the script ends with input and does not look itself, the result reports the window after the last input: changed controls as text, or the path of a saved screenshot (not attached; `Read` it only if you need to see it). When you already know you must see the result, end with `await app.getScreenshot({settle:true})`, which attaches the image: it waits until the window reacts and stops changing, so do not guess `cua.sleep` times. Raise `changeMs` (default 300) for slow actions and `timeoutMs` (default 2000) for long animations. Add `keep:true` to also attach an intermediate screenshot; otherwise only the last one is attached.\n\
Use `cua.diagnostics()` (check OS permissions & screen lock), `cua.listApps()` (returns `{ apps: [...] }`), `cua.listWindows(app)` (returns `{ windows: [...] }`), `cua.sleep(ms)` (or `setTimeout`), `var app = await cua.getApp(name, { windowId? })`, `await app.listWindows()`, `await app.getAXState(opts?)` (returns `rendered_tree`; `fallbackScreenshot:false` disables the automatic image for an empty tree; `disableDiffing:true` for the full tree, `textLimit:<chars>|'max'`, `maxTreeNodes`, `maxTreeDepth`), `await app.getScreenshot()` (preserves same-window indexes; returns `window_id`, `window_bounds`, `screenshot_size`, `notes`), `await app.click(elementIndex)`, `await app.setValue(elementIndex, text)`, `await app.typeText(text)`, `await app.pressKey(key)`, `await app.scroll(dir)`, `await app.drag(...)`, and `await app.waitForSettledState()`.\n\
On Linux X11 and macOS, for browser pages and other windows with controls, write steps like Playwright, all in one call: `var app = await cua.openBrowser({profile,url})` (ordinary Chrome without a debugging port, on the Browser tool's persistent profiles; reuses its open window; default profile from the user's settings; PROFILE_BUSY means another task has it; profile:'system' is the user's everyday Chrome with their sign-ins, in a new window, only for a task that needs those; never use desktop menus for this), `await app.goto(url)`, `await app.getByLabel('Email').fill('a@b.c')`, `await app.getByRole('button',{name:'Next'}).click()`, `await app.getByText('Done').waitFor()`, `await app.waitForURL('/done')`, `await app.url()` ('' on a new tab). On a page you do not know, end every call with `return await app.readPage()`: it waits for the page to react and settle and returns all its text and controls (`[12] push button \"Next\"`, usable as `app.click(12)`), so do not search it with guessed words. Locators wait for one enabled match, fail with the candidates they saw and send input once; also nth/first/last, count, isVisible, textContent, inputValue, allTextContents, press and nested getBy*. In a browser they search the page; `scope:'window'` adds the toolbar and browser prompts. They have no CSS, page JS or DOM. Do not write your own polling or window checks around them.\n\
Check `await app.diagnostics()` for target AX availability. `await app.findElements(query)` returns an array; check enabled and actions. Prefer `await app.findMany(['name','save'])` (one tree, `results:[{query,matches}]`) or `await app.findElementsDetailed(query)` (`matches`); both report `complete,status,scanned,tree_truncated` without screenshots. Incomplete is not absent. On Linux X11 use `await app.clickAndWait({target:{name,role},expect:{name,role}})` for a unique exact button and a newly appearing result; check `verified`, never replay an unverified click.\n\
If AX cannot target a control, take `await app.getScreenshot()` then `await app.clickScreenshot([x,y])` with pixels of the attached image (`screenshot_size`; pass `{width,height}` only if you read the point at another size). One screenshot serves several clicks while the window keeps its size and position. `click([x,y])` uses window units, not Retina pixels. On Linux X11, for an off-screen point call `await app.fitWindow()` on a bound non-menu window, then take a fresh screenshot.\n\
For authorized native passwords on macOS and Linux X11 only, use exactly `cua.fillFromVault()` with top-level vault and target (see dc-vault). This is a fixed host action, not JavaScript. Batch pre-fill checks in one cua_js call. On Linux X11 prefer submit:true for a requested sign-in with the password field focused; visible:true fills a focused, empty ordinary text field such as the account name the same way. Never type or paste a secret.\n\
On Linux, pass top-level display (trusted local X11 only, e.g. ':77'). Omit to reuse the selection (initially DISPLAY); changing it clears JS and AX state. Check diagnostics, listWindows(String(pid)), then getApp(String(pid), {windowId: chosen.window_id}). Pointer and keyboard input bring the window to the front first and stop if it loses the focus; a target point must not be covered. Chrome windows are different: locators, goto, click(index), typeText and pressKey work in a bound window behind others and leave the focus where it is, so do not activate it. `typeText` types into the focused control (`\\n` presses Enter; write text with several lines or paragraphs with `getBy*().fill(text)`, which enters it at once without Enter) and `pressKey` takes combinations such as 'Ctrl+C', so `xdotool` is not needed.\n\
On Linux X11 only, `await app.insertText(elementIndex, text)` inserts non-secret UTF-8 once into a focused empty editable non-password entry via AT-SPI EditableText or a directed plain-text drop on supported Chromium. Only for trusted editors where a drop is authorized; the page may act on it. No clipboard or Enter. Verifies exact readback. Observe on failure, never replay.\n\
On Linux X11 and macOS, `await app.activateWindow()` requests focus for an explicitly bound windowId without clicking; verify the same target again before input. On macOS typeText and pressKey reach a browser window only while it is in front; fill, click and goto work behind other windows. On Linux X11 only, `await app.pasteText(elementIndex, text)` pastes non-secret UTF-8 once into a focused empty text entry without EditableText. Requires an unowned clipboard; verifies exact readback. Observe on failure, never replay. `await app.getAXTree({textLimit:'max'})` returns structured nodes with stable id, parent index, states and safe web routes. `await app.waitForAX(tree => condition, {timeoutMs,intervalMs})` observes until true (timeout 1..120000 ms, interval 50..5000 ms). For a trusted installed user skill specifying its own digest, use exactly `cua.runSkill()` with top-level skill, sha256 and JSON args; no secrets.\n\
On Windows, you can isolate GUI work off-screen without disturbing the user's primary desktop via `await cua.createDesktop()`, `await cua.launchInDesktop('mspaint.exe')`, and `await cua.closeDesktop()`.\n\
Top-level `var` bindings live in this worker only. After restart, reset or timeout, rebind app variables with `cua.getApp` and refresh AX indexes. For stale targets list windows again. `delivered` means input was sent, not that the UI changed: observe before retrying, and stop on disabled controls. Use `nodeRepl.write(value)` for concise output. The latest screenshot is attached with its saved path.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "JavaScript code to evaluate in the persistent CUA QuickJS REPL (top-level await supported)."
                    },
                    "vault": {
                        "type": "string",
                        "description": "One vault://name/field reference for cua.fillFromVault() only."
                    },
                    "target": vault_target_schema(),
                    "submit": {"type":"boolean", "default":false, "description":"Only for cua.fillFromVault() on Linux X11: press Enter once after filling if the same field still has focus. The result then lists the title, headings and field names the window shows next, without field contents. Does not verify sign-in."},
                    "visible": {"type":"boolean", "default":false, "description":"Only for cua.fillFromVault() on Linux X11: the focused field is an ordinary text field that shows the value, such as an account name. Without it only a password field is filled."},
                    "skill": {"type":"string", "description":"Linux cua.runSkill() only: installed personal skill name, not a path."},
                    "sha256": {"type":"string", "pattern":"^[0-9a-f]{64}$", "description":"Expected digest of the reviewed scripts/cua.js."},
                    "args": {"type":"object", "description":"Non-secret JSON data for cua.runSkill() only."},
                    "display": {
                        "type": "string",
                        "pattern": "^:[0-9]+(\\.[0-9]+)?$",
                        "description": "Linux only: trusted local X11 :N[.screen]. Sticky until changed or cua_js_reset; no display discovery."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 100,
                        "description": "Optional per-evaluation timeout in milliseconds."
                    }
                },
                "required": ["code"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            summary: Some("Reset the persistent Computer Use JS REPL and clear cached UI element snapshots".into()),
            name: CUA_JS_RESET_NAME.to_string(),
            description: "Discard all JavaScript bindings in `cua_js`, clear cached Accessibility snapshots and restore the initial Linux DISPLAY selection.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
    ]
}

#[cfg(target_os = "macos")]
use deepseek_code_computer_use::ipc::{fill_secure_field, SecureTarget};
#[cfg(target_os = "linux")]
use deepseek_code_computer_use::platform::linux::{
    SecureFill, SecureTarget,
};

const FILL_FROM_VAULT: &str = "cua.fillFromVault()";

pub(crate) fn is_vault_fill(input: &Value) -> bool {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let valid_target = || {
        serde_json::from_value::<SecureTarget>(input["target"].clone())
            .is_ok_and(|target| target.valid())
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let valid_target = || input["target"].is_object();
    input["code"] == FILL_FROM_VAULT
        && input
            .as_object()
            .is_some_and(|obj| {
                let options: Vec<_> =
                    ["submit", "visible"].iter().filter_map(|key| obj.get(*key)).collect();
                obj.len() == 3 + options.len() && options.iter().all(|v| v.is_boolean())
            })
        && valid_target()
        && input["vault"]
            .as_str()
            .and_then(|s| s.strip_prefix("vault://"))
            .and_then(|s| s.split_once('/'))
            .is_some_and(|(name, field)| {
                deepseek_code_vault::valid_name(name) && deepseek_code_vault::valid_name(field)
            })
}

// Do not pass credentials or a resolver to the persistent VM, even temporarily.
#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn fill_from_vault(input: &Value) -> Result<Value> {
    let submit = input["submit"] == true;
    #[cfg(target_os = "macos")]
    anyhow::ensure!(
        !submit,
        "Vault submit is unsupported on macOS; not filled, Enter not pressed"
    );
    #[cfg(target_os = "macos")]
    anyhow::ensure!(
        input["visible"] != true,
        "Vault fills only password fields on macOS; not filled"
    );
    let target = serde_json::from_value(input["target"].clone())
        .map_err(|_| anyhow!("Invalid native password target"))?;
    let reference = input["vault"]
        .as_str()
        .ok_or_else(|| anyhow!("Missing Vault reference"))?;
    let refs = super::vault::current().ok_or_else(|| anyhow!("No foreground Vault access"))?;
    VAULT_FILLED.store(true, Ordering::Relaxed);
    #[cfg(target_os = "macos")]
    let (message, enter) = {
        fill_secure_field(target, || refs.resolve_exact(reference).ok()).await?;
        (
            "Password field write accepted. Enter not pressed. Verify sign-in separately.",
            Some(false),
        )
    };
    #[cfg(target_os = "linux")]
    let visible = input["visible"] == true;
    #[cfg(target_os = "linux")]
    let (done, next) =
        next_step::fill_and_report(target, visible, submit, || refs.resolve_exact(reference).ok()).await?;
    #[cfg(target_os = "macos")]
    let next: Option<String> = None;
    #[cfg(target_os = "linux")]
    let (message, enter) = match done {
        SecureFill::Filled if visible => ("Filled the visible text field. Enter not pressed. Do not read or capture it unless the value is not secret.", Some(false)),
        SecureFill::EnterSent if visible => ("Filled the visible text field. Enter pressed once. Check which step the page shows next.", Some(true)),
        SecureFill::Filled => ("Filled the password field. Enter not pressed. Verify sign-in separately.", Some(false)),
        SecureFill::UnconfirmedField => ("Filled the focused field. Password field not confirmed; Enter not pressed. Do not take a screenshot before submission.", Some(false)),
        SecureFill::TargetChanged => ("Filled the field. Target or focus changed or could not be reverified; Enter not pressed. Do not refill or take a screenshot.", Some(false)),
        SecureFill::EnterSent => ("Filled the password field. Enter pressed once. Verify sign-in separately.", Some(true)),
        SecureFill::EnterUncertain => ("Filled the field. Enter delivery uncertain; do not replay or take a screenshot. Verify sign-in separately.", None),
    };
    let message = match next {
        Some(next) => format!("{message}\n{next}"),
        None => message.to_owned(),
    };
    Ok(json!({"success":true, "filled":true, "enter_pressed":enter, "message":message}))
}

pub async fn execute_cua_js(input: Value) -> Result<Value> {
    let code = input["code"]
        .as_str()
        .ok_or_else(|| anyhow!("code is required"))?;
    if input.get("vault").is_some()
        || input.get("target").is_some()
        || input.get("submit").is_some()
        || input.get("visible").is_some()
        || code == FILL_FROM_VAULT
    {
        anyhow::ensure!(
            is_vault_fill(&input),
            "Expected only cua.fillFromVault(), vault, target and optional boolean submit and visible"
        );
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            // A named type keeps the X11 and D-Bus futures out of the caller's `Send` check.
            let fill: futures::future::BoxFuture<'_, Result<Value>> =
                Box::pin(fill_from_vault(&input));
            return fill.await;
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        anyhow::bail!("Native Vault fill requires macOS or Linux X11");
    }
    anyhow::ensure!(
        !code.contains("vault://"),
        "Do not put Vault references in JavaScript"
    );
    let timeout_ms = input.get("timeout_ms").and_then(Value::as_u64);
    let scripted = code == "cua.runSkill()";
    anyhow::ensure!(
        scripted
            || ["skill", "sha256", "args"]
                .iter()
                .all(|k| input.get(*k).is_none()),
        "skill, sha256 and args require cua.runSkill()"
    );
    #[cfg(target_os = "linux")]
    {
        use deepseek_code_computer_use::platform::linux::LinuxBackend;
        let requested = match input.get("display") {
            Some(Value::String(d)) => Some(LinuxBackend::for_display(d)?),
            Some(_) => return Err(anyhow!("display must be a local X11 string like :77")),
            None => None,
        };
        let mut current = LINUX_REPL.lock().await;
        if scripted {
            // Do not share writable globals, previous screenshots or input indexes
            // with scripts. Always require an explicit local display for a skill.
            let backend = requested.ok_or_else(|| anyhow!("CUA skill requires display"))?;
            let source = skill::source(&input)?;
            let session = Arc::new(CuaSession::new(Arc::new(backend)));
            return CuaReplRuntime::new(session)?
                .eval(&source, timeout_ms)
                .await;
        }
        let selected = current.as_ref().and_then(|(old, _)| old.as_deref());
        if current.is_none() || requested.as_ref().is_some_and(|d| d.display() != selected) {
            let backend = requested.unwrap_or_default();
            let selection = backend.display().map(str::to_owned);
            let session = CuaSession::new(Arc::new(backend));
            *current = Some((selection, CuaReplRuntime::new(Arc::new(session))?));
        }
        current.as_ref().unwrap().1.eval(code, timeout_ms).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        if scripted || input.get("display").is_some() {
            return Err(anyhow!("display is only supported on Linux X11"));
        }
        global_runtime()?.eval(code, timeout_ms).await
    }
}

#[tokio::test]
async fn cua_vault_rejects_script_mixing_and_missing_foreground_access() {
    let target = if cfg!(target_os = "linux") {
        json!({"app":"Test", "pid":123, "window_id":":77/123/0x1", "exe":"/opt/test"})
    } else {
        json!({"app":"Test", "pid":123, "window_id":"1", "identifier":"password", "cdhash":"0".repeat(40)})
    };
    let input = json!({"code":FILL_FROM_VAULT, "vault":"vault://demo/password", "target":target});
    assert!(is_vault_fill(&input));
    assert!(execute_cua_js(input.clone()).await.is_err());
    for submit in [false, true] {
        let mut valid = input.clone();
        valid["submit"] = json!(submit);
        assert!(is_vault_fill(&valid));
        assert!(execute_cua_js(valid.clone()).await.is_err());
        valid["visible"] = json!(true);
        assert!(is_vault_fill(&valid));
        valid["key"] = json!("Tab");
        assert!(!is_vault_fill(&valid));
    }
    assert!(execute_cua_js(json!({"code":"return 1", "submit":true}))
        .await
        .is_err());
    for (key, value) in [
        ("submit", json!("true")),
        ("submit", json!(1)),
        ("visible", json!("true")),
        ("submit", json!(null)),
        ("submit", json!({"key":"Enter"})),
        ("code", json!("nodeRepl.write('should not run')")),
        ("vault", json!("vault://demo/password vault://demo/other")),
        ("vault", json!("vault://demo/password/extra")),
        ("vault", json!("not-a-reference")),
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        ("target", json!({})),
        ("timeout_ms", json!(100)),
    ] {
        let mut bad = input.clone();
        bad[key] = value;
        assert!(!is_vault_fill(&bad));
        assert!(execute_cua_js(bad).await.is_err());
    }
    let code = json!({"code":"nodeRepl.write('vault://demo/password')"});
    assert!(execute_cua_js(code).await.is_err());
}

pub async fn execute_cua_js_reset(_input: Value) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        *LINUX_REPL.lock().await = None;
        Ok(json!({
            "success": true,
            "message": "CUA QuickJS REPL, Accessibility snapshot cache and Linux display selection reset."
        }))
    }
    #[cfg(not(target_os = "linux"))]
    global_runtime()?.reset().await
}

/// Format a `cua_js` or `cua_js_reset` JSON result into clean plain text,
/// stripping metadata/null fields (`fresh_vm`, `tool_calls`, `mime_type`, etc.).
/// Returns `None` if `value` is not a recognized CUA result object.
pub fn format_cua_result_text(value: &Value, include_screenshot_path: bool) -> Option<String> {
    let obj = value.as_object()?;
    let is_error = obj.get("is_error").and_then(Value::as_bool) == Some(true)
        || obj.get("success").and_then(Value::as_bool) == Some(false);
    if is_error {
        if let Some(err) = obj.get("error").and_then(Value::as_str) {
            let trimmed = err.trim();
            if !trimmed.is_empty() {
                if trimmed.ends_with(" is not defined") {
                    return Some(format!("Error: {trimmed}\nCheck the variable name. After worker restart, reset or timeout, rebind with cua.getApp() and refresh getAXState(); ToolLoad does not restore JS variables."));
                }
                return Some(if trimmed.starts_with("Error:") {
                    trimmed.to_owned()
                } else {
                    format!("Error: {trimmed}")
                });
            }
        }
        return None;
    }

    // `cua_js_reset` returns `{ "success": true, "message": "..." }`.
    if let Some(message) = obj.get("message").and_then(Value::as_str) {
        if !obj.contains_key("output") && !obj.contains_key("value") {
            return Some(message.trim_end().to_owned());
        }
    }

    // Require at least one `cua_js` payload field so arbitrary JSON objects are untouched.
    if !obj.contains_key("output")
        && !obj.contains_key("value")
        && !obj.contains_key("screenshot_path")
    {
        return None;
    }

    let mut sections: Vec<String> = Vec::new();
    if let Some(lines) = obj.get("output").and_then(Value::as_array) {
        let joined = lines
            .iter()
            .filter_map(|item| match item {
                Value::String(s) => Some(s.as_str().to_owned()),
                Value::Null => None,
                other => Some(other.to_string()),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let trimmed = joined.trim_end();
        if !trimmed.is_empty() {
            sections.push(trimmed.to_owned());
        }
    }

    if let Some(ret) = obj.get("value").filter(|v| !v.is_null()) {
        let rendered = match ret {
            Value::String(s) => s.trim_end().to_owned(),
            Value::Number(_) | Value::Bool(_) => ret.to_string(),
            other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
        };
        if !rendered.is_empty() {
            if sections.is_empty() {
                sections.push(rendered);
            } else if rendered.contains('\n') {
                sections.push(format!("Return:\n{rendered}"));
            } else {
                sections.push(format!("=> {rendered}"));
            }
        }
    }

    if let Some(report) = obj.get("after_input").and_then(Value::as_str) {
        sections.push(report.to_owned());
    }

    let kept = obj.get("kept_screenshot_paths").and_then(Value::as_array);
    for path in kept
        .into_iter()
        .flatten()
        .chain(obj.get("screenshot_path"))
        .filter_map(Value::as_str)
        .filter(|p| !p.is_empty())
    {
        if include_screenshot_path {
            sections.push(format!("[screenshot: {path}]"));
        } else {
            sections.push("[screenshot attached]".to_owned());
        }
    }

    if obj.get("fresh_vm").and_then(Value::as_bool) == Some(true) {
        sections.insert(
            0,
            "[New JS runtime: no variables from earlier calls.]".into(),
        );
    }
    Some(sections.join("\n"))
}

/// Format a `computer_control` / `computer_use` JSON result into clean plain text,
/// stripping wrapper JSON and null/metadata fields (`error: null`, `mime_type`, `success`).
pub fn format_computer_control_result_text(
    value: &Value,
    include_screenshot_path: bool,
) -> Option<String> {
    let obj = value.as_object()?;
    let action = obj.get("action").and_then(Value::as_str);
    let is_error = obj.get("is_error").and_then(Value::as_bool) == Some(true)
        || obj.get("success").and_then(Value::as_bool) == Some(false);
    if is_error {
        let err = obj
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let prefix = match action {
            Some(act) if !act.is_empty() => format!("Error ({act}): "),
            _ => "Error: ".to_owned(),
        };
        return Some(if err.starts_with("Error:") {
            err.to_owned()
        } else {
            format!("{prefix}{err}")
        });
    }

    let act = action?;
    if let Some(warning) = obj.get("warning").and_then(Value::as_str) {
        return Some(format!("{act} dispatched; UI change unverified. {warning}"));
    }
    let mut lines: Vec<String> = Vec::new();
    let duration = obj
        .get("duration_ms")
        .and_then(Value::as_u64)
        .filter(|&ms| ms > 0);
    let headline = match duration {
        Some(ms) => format!("{act} completed ({ms}ms)"),
        None => format!("{act} completed"),
    };
    lines.push(headline);

    if let Some(path) = obj
        .get("screenshot_path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if include_screenshot_path {
            lines.push(format!("screenshot: {path}"));
        } else {
            lines.push("[screenshot attached]".to_owned());
        }
    }
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use deepseek_code_computer_use::{
        ActionOutcome, AppSnapshot, AppSummary, ClickRequest, CuaResult, DragRequest,
        ElementIdentity, ElementNode, ObserveRequest, PlatformBackend, PressKeyRequest, Rect,
        ScrollRequest, SecondaryActionRequest, SetValueRequest, TypeTextRequest, WindowSummary,
    };

    struct StubBackend;

    #[tokio::test]
    async fn searches_distinguish_missing_incomplete_and_unavailable_without_screenshots() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        let run = |code: &'static str| rt.eval(code, None);
        let found = run("var app = await cua.getApp('DemoApp'); return await app.findMany(['OK','absent','button'],{profile:true})").await.unwrap();
        assert_eq!(
            found["tool_calls"], 2,
            "one safety check and one read: {found}"
        );
        let batch = &found["value"];
        assert_eq!(batch["complete"], true);
        assert_eq!(
            batch["results"][0]["matches"],
            batch["results"][2]["matches"]
        );
        assert_eq!(batch["results"][0]["matches"][0]["index"], 0);
        assert_eq!(batch["results"][1]["matches"], json!([]));
        assert_eq!(batch["profile"]["screenshots"], 0);
        assert!(!batch.to_string().contains("sensitive fixture"));
        let partial = run("return await app.findElementsDetailed('absent',{maxTreeNodes:1})")
            .await
            .unwrap();
        assert_eq!(partial["value"]["complete"], false);
        assert_eq!(partial["value"]["status"], "truncated");
        let strict = run("await app.findElements('OK',{strict:true,maxTreeNodes:1})")
            .await
            .unwrap();
        assert!(strict["error"].as_str().unwrap().contains("truncated"));
        let empty = run("var off = await cua.getApp('NoAX'); return [await off.diagnostics(), await off.findElements('OK')]").await.unwrap();
        assert_eq!(empty["value"][0]["ax_ready"], false);
        assert_eq!(empty["value"][0]["status"], "target_not_registered");
        assert_eq!(empty["value"][1], json!([]));
        assert!(empty.get("screenshot_path").is_none());
    }

    /// Locators against a scripted page: `tree` answers every read.
    async fn locate(body: &str) -> Value {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        rt.eval(
            &format!(
                r#"
            const base = await cua.getApp('Active'), sent = [];
            const node = (index, parent, role, name, extra = {{}}) => ({{index, parent, depth: parent === undefined ? 0 : parent + 1,
                id:'n'+index, role, name, enabled:true, states:['visible','showing'], primary_action:'press', ...extra}});
            let nodes = [node(0, undefined, 'frame', 'Shop'), node(1, 0, 'push button', 'Reload'),
                node(2, 0, 'document web', 'Shop', {{url:'http://a.test/'}}),
                node(3, 2, 'dialog', 'Pay'), node(4, 3, 'push button', 'Save  card'), node(5, 2, 'push button', 'Save'),
                node(6, 2, 'entry', 'Email', {{editable:true, text:'', interfaces:['EditableText']}}),
                node(7, 2, 'password text', undefined, {{is_password:true, editable:true}}),
                node(8, 2, 'paragraph', 'All done'), node(9, 8, 'static', 'All done')];
            const app = {{...base, async getAXTree() {{ return {{nodes}}; }},
                async click(at) {{ sent.push(['click', at]); }},
                async setValue(at, text) {{ sent.push(['set', at, text]); nodes = nodes.map(n => n.index === at ? {{...n, text}} : n); }}}};
            const fails = async work => {{ try {{ await work; return 'ok'; }} catch (e) {{ return String(e); }} }};
            const quick = {{timeoutMs:120, intervalMs:50}};
            {body}"#
            ),
            None,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn locators_find_one_control_in_the_page_and_send_input_once() {
        let result = locate(
            r#"
            await app.getByRole('dialog').getByRole('button', {name:'save card'}).click();
            await app.getByRole('button', {name:/^save$/i}).click();
            await app.getByLabel('email').fill('a@b.c');
            return [sent, await app.getByRole('button').count(), await app.getByRole('button', {scope:'window'}).count(),
                await app.getByText('all done').textContent(), await app.getByRole('button').last().textContent(),
                await app.getByRole('link').isVisible(), await app.getByLabel('Email').inputValue()];"#,
        )
        .await;
        assert_eq!(
            result["value"],
            json!([[["click", 4], ["click", 5], ["set", 6, "a@b.c"]], 2, 3, "All done", "Save", false, "a@b.c"]),
            "{result}"
        );
    }

    #[tokio::test]
    async fn locators_refuse_ambiguous_disabled_missing_and_password_targets() {
        let result = locate(
            r#"
            const out = [await fails(app.getByRole('button', {name:'Save'}).click(quick)),
                await fails(app.getByRole('button', {name:'Reload'}).click(quick)),
                await fails(app.getByRole('button', {name:'Buy'}).click(quick)),
                await fails(app.getByRole('password').fill('x', quick)),
                (nodes[6].states.push('singleLine'), await fails(app.getByLabel('Email').fill('a\nb', quick)))];
            nodes = nodes.map(n => ({...n, enabled:false}));
            out.push(await fails(app.getByRole('button', {name:'Save', exact:true}).click(quick)));
            return [sent.length, ...out];"#,
        )
        .await;
        let out = &result["value"];
        assert_eq!(out[0], 0, "{result}");
        for (index, text) in [
            (1, "2 matches"),
            (2, "scope:'window'"),
            (3, "present: push button \"Save card\""),
            (4, "never types passwords"),
            (5, "one line"),
            (6, "disabled"),
        ] {
            assert!(out[index].as_str().unwrap().contains(text), "{text}: {result}");
        }
    }

    #[tokio::test]
    async fn read_page_tells_the_page_once_and_waits_for_a_reaction() {
        let result = locate(
            r#"
            nodes.push(node(10, 2, 'heading', 'Fees'), node(11, 10, 'static', 'Fees'), node(12, 2, 'paragraph', ''),
                node(13, 12, 'static', 'ready in '), node(14, 12, 'static', '3 days'),
                node(15, 2, 'link', 'Help'), node(16, 15, 'static', 'Help'),
                node(17, 2, 'check box', 'I agree', {enabled:false}), node(18, 2, 'combo box', 'Type'),
                node(19, 18, 'menu item', 'Pick one', {states:['visible','showing','selected']}), node(20, 18, 'menu item', 'Savings', {states:[]}));
            const first = await app.readPage();
            const all = nodes;
            nodes = nodes.map(n => n.index === 3 ? {...n, states:['visible','showing','modal']} : n);
            const dialog = await app.readPage();
            // The page answers a click only after a while.
            nodes = all;
            await app.readPage();
            await base.pressKey('Tab');
            let reads = 0;
            app.getAXTree = async () => ({nodes: ++reads < 4 ? all : all.slice(0, 3)});
            const after = await app.readPage();
            return [first, dialog, after, await fails(app.readPage({maxChars:1}))];"#,
        )
        .await;
        let out = &result["value"];
        assert_eq!(
            out[0],
            "Page \"Shop\" http://a.test/\n[4] push button \"Save card\"\n[5] push button \"Save\"\n[6] entry \"Email\"\n[7] password text\nAll done\n# Fees\nready in 3 days\n[15] link \"Help\"\n[17] check box \"I agree\" (not checked, disabled)\n[18] combo box \"Type\" = \"Pick one\"; options: Pick one | Savings",
            "{result}"
        );
        assert_eq!(
            out[1],
            "Page \"Shop\" http://a.test/\nOpen dialog \"Pay\", the page behind it is left out:\n[4] push button \"Save card\"",
            "{result}"
        );
        assert_eq!(out[2], "Page \"Shop\" http://a.test/", "{result}");
        assert!(out[3].as_str().unwrap().contains("maxChars"), "{result}");
    }

    #[tokio::test]
    async fn read_page_keeps_list_content_and_long_text_and_says_labels_once() {
        let result = locate(
            r#"
            const long = 'word '.repeat(60).trim();
            nodes = [...nodes.slice(0, 3), node(3, 2, 'list item', ''), node(4, 3, 'static', 'Saved jobs'), node(5, 3, 'link', 'Open'),
                node(6, 2, 'list item', 'Card'), node(7, 6, 'push button', 'Pay'),
                node(8, 2, 'list item', 'Plain'), node(9, 8, 'static', 'Plain'),
                node(10, 2, 'radio button', 'Ask first'), node(11, 2, 'static', 'Ask first'),
                node(12, 2, 'section', ''), node(13, 12, 'static', 'City'), node(14, 2, 'entry', 'City'),
                node(15, 2, 'paragraph', ''), node(16, 15, 'static', long)];
            return [await app.readPage(), long];"#,
        )
        .await;
        let out = &result["value"];
        let long = out[1].as_str().unwrap();
        assert_eq!(
            out[0],
            format!("Page \"Shop\" http://a.test/\nSaved jobs\n[5] link \"Open\"\n[6] list item \"Card\"\n[7] push button \"Pay\"\n[8] list item \"Plain\"\n[10] radio button \"Ask first\" (not checked)\n[14] entry \"City\"\n{long}"),
            "{result}"
        );
    }

    #[tokio::test]
    async fn a_page_that_never_finishes_loading_is_used_once_it_stands_still() {
        let result = locate(
            r#"
            const busy = ['visible', 'showing', 'busy'];
            app.pressKey = async key => {
                if (key === 'Enter') nodes = nodes.map(n => n.url ? {...n, id:'new', url:'http://a.test/x', states:busy} : n);
            };
            app.typeText = async () => {};
            const start = Date.now(), opened = await app.goto('http://a.test/x', {timeoutMs:9000}), took = Date.now() - start;
            const text = await app.readPage(), read = Date.now() - start - took;
            // Nothing to use yet: keep waiting.
            app.pressKey = async key => { if (key === 'Enter') nodes = nodes.slice(0, 3).map(n => n.url ? {...n, id:'empty', url:'http://a.test/y'} : n); };
            return [opened, took >= 2000 && took < 5000, text.includes('Save'), read < 4000, await fails(app.goto('http://a.test/y', {timeoutMs:3000}))];"#,
        )
        .await;
        let out = &result["value"];
        assert_eq!(out[0]["url"], "http://a.test/x", "{result}");
        assert_eq!(out[0]["loading"], true, "{result}");
        assert_eq!((&out[1], &out[2], &out[3]), (&json!(true), &json!(true), &json!(true)), "{result}");
        assert!(out[4].as_str().unwrap().contains("still loading"), "{result}");
    }

    #[tokio::test]
    async fn fill_drops_long_and_several_line_text_and_types_only_after_a_refusal() {
        let result = locate(
            r#"
            const long = 'text '.repeat(40).trim() + ' end', lines = 'one\ntwo';
            const attempt = async (value, {error, extra = {}, rich} = {}) => {
                const keys = [], put = text => { nodes = nodes.map(n => n.index === 6 ? {...n, text} : n); };
                nodes = nodes.slice(0, 10).map(n => n.index === 6 ? {...n, interfaces:['Text'], focused:true, text:'', states:['visible','showing'], ...extra} : n);
                if (rich) nodes.push(node(10, 6, 'paragraph', ''));
                app.pressKey = async key => { keys.push(key); if (key === 'Delete') put(''); };
                app.typeText = async text => { keys.push('type'); put(text); };
                app.insertText = async (at, text) => { keys.push('drop' + at); if (error) throw Error(error); put(text); };
                return [await fails(app.getByLabel('Email').fill(value, {timeoutMs:400, intervalMs:50})), keys.join()];
            };
            const refused = 'unsupported on this platform: entry did not accept it; nothing was inserted';
            return [await attempt('a@b.c'), await attempt(long), await attempt(lines), await attempt(long, {extra:{text:'old'}}),
                await attempt(long, {error:refused}), await attempt(lines, {error:refused}),
                await attempt(long, {error:'action delivery uncertain: timed out'}),
                await attempt('a@b.c', {rich:true}), await attempt('a@b.c', {rich:true, error:refused}),
                await attempt(lines, {extra:{states:['visible','showing','singleLine'], text:'old'}})];"#,
        )
        .await;
        let out = &result["value"];
        for (at, keys) in [
            (0, "type"),
            (1, "drop6"),
            (2, "drop6"),
            (3, "Ctrl+A,Delete,drop6"),
            (4, "drop6,type"),
            (7, "drop6"),
            (8, "drop6,Ctrl+A,type"),
        ] {
            assert_eq!(out[at], json!(["ok", keys]), "{at}: {result}");
        }
        for (at, keys, why) in [
            (5, "drop6", "the field is empty"),
            (6, "drop6", "uncertain"),
            (9, "", "nothing was changed"),
        ] {
            assert_eq!(out[at][1], keys, "{at}: {result}");
            assert!(out[at][0].as_str().unwrap().contains(why), "{at}: {result}");
        }
    }

    #[tokio::test]
    async fn fill_keeps_the_quoted_message_of_a_reply() {
        let result = locate(
            r#"
            const quote = 'From: Shop Sent: Friday To: me Subject: Your order Hello, the blue table ships on Monday.';
            const attempt = async (value, after, error) => {
                const keys = [], put = text => { nodes = nodes.map(n => n.index === 6 ? {...n, text: text + after} : n); };
                nodes = [...nodes.slice(0, 10).map(n => n.index === 6 ? {...n, interfaces:['Text'], focused:true, text:''} : n),
                    node(10, 6, 'paragraph', '', {text:quote})];
                app.pressKey = async key => { keys.push(key); };
                app.typeText = async text => { keys.push('type'); put(text); };
                app.insertText = async (at, text) => { keys.push('drop'); if (error) throw Error(error); put(text);
                    throw Error('action delivery uncertain: insert readback mismatch; inspect the entry, do not repeat insertion'); };
                return [await fails(app.getByLabel('Email').fill(value, {timeoutMs:300, intervalMs:50})), keys.join()];
            };
            return [await attempt('Thank you,\nAnna', '\n\u200b\n' + quote), await attempt('Thank you', ' ' + quote, 'safety denial: covered'),
                await attempt('Thank you', ' and a text that nobody had written before'), await attempt('Thank you', 's')];"#,
        )
        .await;
        let out = &result["value"];
        assert_eq!(out[0], json!(["ok", "drop"]), "{result}");
        assert_eq!(out[1], json!(["ok", "drop,Ctrl+Home,type"]), "{result}");
        for at in [2, 3] {
            assert!(out[at][0].as_str().unwrap().contains("something else"), "{result}");
        }
    }

    #[tokio::test]
    async fn goto_starts_over_once_when_another_window_takes_the_focus() {
        let result = locate(
            r#"
            const lost = 'typed 3 of 14 characters, then stopped: safety denial: XTEST requires the selected X11 window to be focused.';
            const visit = async errors => {
                const keys = [];
                app.pressKey = async key => {
                    keys.push(key);
                    if (key === 'Enter') nodes = nodes.map(n => n.url ? {...n, id:'new', url:'http://a.test/x'} : n);
                };
                app.typeText = async () => { keys.push('type'); if (errors.length) throw Error(errors.shift()); };
                return [await fails(app.goto('http://a.test/x', {timeoutMs:2000})), keys.join()];
            };
            return [await app.url(), await visit([lost]), await visit([lost, lost]), await visit(['a key is held down'])];"#,
        )
        .await;
        let out = &result["value"];
        assert_eq!(out[0], "http://a.test/", "{result}");
        assert_eq!(
            out[1],
            json!(["ok", "Ctrl+L,type,Ctrl+L,type,Delete,Enter"]),
            "{result}"
        );
        assert_eq!(out[2][1], "Ctrl+L,type,Ctrl+L,type", "{result}");
        assert_eq!(out[3][1], "Ctrl+L,type", "{result}");
    }

    #[tokio::test]
    async fn goto_keeps_a_window_whose_controls_cannot_be_read() {
        let result = locate(
            r#"
            const keys = [], lost = 'platform error: AT-SPI2: PID 7 is not registered on the session accessibility bus';
            app.getAXTree = async () => { throw Error(lost); };
            app.pressKey = async key => { keys.push(key); };
            app.typeText = async text => { keys.push(text); };
            app.getScreenshot = async () => { keys.push('shot'); return {window_title:'A'}; };
            const opened = await app.goto('http://a.test/x');
            app.getAXTree = async () => { throw Error('platform error: AT-SPI2: broken'); };
            return [opened, keys.splice(0), await fails(app.goto('http://a.test/x', quick)), keys];"#,
        )
        .await;
        let out = &result["value"];
        assert_eq!(out[0], json!({"title":"A", "verified":false}), "{result}");
        assert_eq!(
            out[1],
            json!(["Ctrl+L", "http://a.test/x", "Delete", "Enter", "shot"]),
            "{result}"
        );
        assert!(result["output"].to_string().contains("exposes no controls"), "{result}");
        assert!(out[2].as_str().unwrap().contains("broken"), "{result}");
        assert_eq!(out[3], json!([]), "{result}");
    }

    #[tokio::test]
    async fn goto_presses_enter_only_on_the_address_it_typed() {
        let result = locate(
            r#"
            const visit = async held => {
                const keys = [];
                nodes = [...nodes.slice(0, 10), node(10, 0, 'entry', 'Address and search bar', {focused:true, text:''})];
                app.pressKey = async key => {
                    keys.push(key);
                    if (key === 'Enter') nodes = nodes.map(n => n.url ? {...n, id:'new' + held.length, url:'http://a.test/jobs/x'} : n);
                };
                app.typeText = async () => { keys.push('type'); nodes[10] = {...nodes[10], text: held.shift()}; };
                return [await fails(app.goto('http://a.test/jobs/x', {timeoutMs:3000})), keys.filter(k => k !== 'Delete').join()];
            };
            const ok = 'http://a.test/jobs/x';
            return [await visit([ok]), await visit(['/x', ok]), await visit(['/x', '/x', '/x'])];"#,
        )
        .await;
        let out = &result["value"];
        assert_eq!(out[0], json!(["ok", "Ctrl+L,type,Enter"]), "{result}");
        assert_eq!(out[1], json!(["ok", "Ctrl+L,type,Ctrl+L,type,Enter"]), "{result}");
        assert_eq!(out[2][1], "Ctrl+L,type,Ctrl+L,type,Ctrl+L,type", "{result}");
        assert!(out[2][0].as_str().unwrap().contains("Enter was not pressed"), "{result}");
    }

    #[tokio::test]
    async fn locators_wait_for_appearing_and_disappearing_controls() {
        let result = locate(
            r#"
            let reads = 0; const all = nodes;
            app.getAXTree = async () => { if (++reads < 3) throw Error('target not found: no unique title and geometry match for PID 1'); return {nodes: reads < 5 ? all.slice(0, 3) : all}; };
            await app.getByText('All done').waitFor({intervalMs:50});
            const seen = reads;
            app.getAXTree = async () => ({nodes: ++reads < seen + 3 ? all : all.slice(0, 3)});
            await app.getByRole('dialog').waitFor({state:'hidden', intervalMs:50});
            app.getAXTree = async () => { throw Error('permission required'); };
            return [seen, reads - seen, await fails(app.getByRole('dialog').waitFor()), await app.waitForURL && await fails(app.waitForURL(''))];"#,
        )
        .await;
        let out = &result["value"];
        assert_eq!(out[0], 5, "{result}");
        assert_eq!(out[1], 3, "{result}");
        assert!(out[2].as_str().unwrap().contains("permission required"));
        assert!(out[3].as_str().unwrap().contains("requires part of the URL"));
    }

    #[tokio::test]
    async fn click_and_wait_checks_before_input_and_never_replays_on_timeout() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        let result = rt
            .eval(
                r#"
            const target = {name:'OK', role:'button'};
            const expect = {name:'Next', role:'button'};
            let clicks = 0;
            const observe = async name => {
                const app = await cua.getApp(name);
                return {...app, click(...args) { clicks++; return app.click(...args); }};
            };
            const disabled = await observe('Disabled');
            const active = await observe('Active');
            const blocked = await disabled.clickAndWait({target, expect});
            const already = await active.clickAndWait({target, expect:target});
            const timeout = await active.clickAndWait({target, expect, timeoutMs:100});
            return [clicks, blocked.delivered, already.delivered, timeout];
        "#,
                None,
            )
            .await
            .unwrap();
        let values = &result["value"];
        assert_eq!(values[0], 1, "{result}");
        assert_eq!(values[1], false);
        assert_eq!(values[2], false);
        assert_eq!(values[3]["delivered"], true);
        assert_eq!(values[3]["verified"], false);
        assert!(values[3]["reason"]
            .as_str()
            .unwrap()
            .contains("AX wait timed out"));
    }

    #[tokio::test]
    async fn ax_wait_resamples_only_partial_reads_and_keeps_the_deadline() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        let result = rt
            .eval(
                r#"
            const changing = await cua.getApp('Changing');
            let calls = 0;
            await changing.waitForAX(t => { calls++; return !t.tree_truncated; });
            return calls;
        "#,
                None,
            )
            .await
            .unwrap();
        assert_eq!(result["value"], 1, "{result}");
        for (app, expr, error) in [
            ("Partial", "getAXTree()", "Incomplete structured AX tree"),
            (
                "Partial",
                "waitForAX(()=>true)",
                "Incomplete structured AX tree",
            ),
            (
                "Partial",
                "waitForAX(()=>true,{timeoutMs:20})",
                "AX wait timed out",
            ),
            (
                "Partial",
                "waitForAX(()=>true,{maxTreeNodes:1})",
                "node limit",
            ),
            ("Switched", "waitForAX(()=>true)", "AX window changed"),
        ] {
            let res = rt
                .eval(&format!("await (await cua.getApp('{app}')).{expr}"), None)
                .await
                .unwrap();
            assert!(
                res["error"].as_str().is_some_and(|v| v.contains(error)),
                "{res}"
            );
        }
    }

    #[tokio::test]
    async fn ax_wait_interrupts_a_slow_read_and_drops_old_indexes() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        let first = rt
            .eval(
                "var slow = await cua.getApp('Slow'); return await slow.findElements('OK')",
                None,
            )
            .await
            .unwrap();
        assert_eq!(first["value"][0]["index"], 0);
        let wait = rt.eval("await slow.waitForAX(() => true,{timeoutMs:50})", None);
        let result = tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .unwrap()
            .unwrap();
        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .contains("AX wait timed out"),
            "{result}"
        );
        let stale = rt.eval("await slow.click(0)", None).await.unwrap();
        assert!(stale["error"]
            .as_str()
            .unwrap()
            .contains("no active snapshot"));
    }

    #[tokio::test]
    async fn combined_observation_returns_the_settled_image_and_rejects_window_changes() {
        let handler = CuaToolHandler {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            system_window: Arc::default(),
            session: Arc::new(CuaSession::new(Arc::new(StubBackend))),
            screenshots: Arc::default(),
        };
        let args = |app| json!({"app":app, "include_ax":true, "include_screenshot":true, "settle":true, "profile":true});
        let shot = handler.observe(args("Combined")).await.unwrap();
        assert_eq!(shot["profile"]["screenshots"], 2);
        assert_eq!(shot["settled"], true);
        assert_eq!(shot["has_screenshot"], true);
        assert_eq!(shot["element_count"], 1);
        assert!(handler.observe(args("Resized")).await.is_err());
    }

    #[tokio::test]
    async fn missing_screenshot_retries_only_changing_frames_and_explains_failures() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        let result = rt
            .eval(
                r#"
            var small = await cua.getApp('Minimized');
            const first = await small.getScreenshot({settle:true, profile:true});
            await small.getAXStateAndScreenshot();
            var changing = await cua.getApp('Changing');
            await changing.getScreenshot({settle:true, timeoutMs:0});
            return first.profile.screenshots;
        "#,
                None,
            )
            .await
            .unwrap();
        assert_eq!(result["success"], true, "{result}");
        assert_eq!(result["value"], 1);
        assert_eq!(
            result["output"],
            json!([
                "screenshot unavailable: window is unmapped or too small",
                "screenshot unavailable: window is unmapped or too small",
                "screenshot unavailable: title changed"
            ])
        );

        let handler = CuaToolHandler {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            system_window: Arc::default(),
            session: Arc::new(CuaSession::new(Arc::new(StubBackend))),
            screenshots: Default::default(),
        };
        let shot = handler
            .observe(json!({"app":"Recovering", "include_ax":false,
            "include_screenshot":true, "settle":true, "profile":true}))
            .await
            .unwrap();
        assert_eq!(shot["profile"]["screenshots"], 3, "{shot}");
        assert_eq!(shot["settled"], true);
        assert_eq!(shot["has_screenshot"], true);
    }

    /// "Frames" shows a scripted reaction, "Busy" never stops changing.
    fn stub_frame(app: &str) -> Option<ScreenshotPayload> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static FRAMES: AtomicUsize = AtomicUsize::new(0);
        static BUSY: AtomicUsize = AtomicUsize::new(0);
        let shade = match app {
            // Unchanged for two more captures, one transition, then still.
            "Frames" => *[1, 1, 1, 2, 3].get(FRAMES.fetch_add(1, Ordering::SeqCst)).unwrap_or(&3),
            "Busy" => BUSY.fetch_add(1, Ordering::SeqCst) as u8,
            "Combined" | "Resized" | "Recovering" | "ChromeEmpty" | "OtherEmpty" => 8,
            _ => return None,
        };
        Some(ScreenshotPayload {
            png_bytes: frame_png(shade),
            width: 200,
            height: 200,
            mime_type: "image/png".into(),
        })
    }

    fn frame_png(shade: u8) -> Vec<u8> {
        deepseek_code_computer_use::contract::encode_bgra_to_png(200, 200, &[shade; 200 * 200 * 4]).unwrap()
    }

    #[tokio::test]
    async fn settled_screenshot_waits_for_the_reaction_and_reports_a_busy_window() {
        let screenshots = Arc::new(Mutex::new(Screenshots::default()));
        let handler = CuaToolHandler {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            system_window: Arc::default(),
            session: Arc::new(CuaSession::new(Arc::new(StubBackend))),
            screenshots: screenshots.clone(),
        };
        let observe = |app: &str, extra: Value| {
            let mut args = json!({"app": app, "include_ax": false, "include_screenshot": true});
            args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            handler.observe(args)
        };

        let first = observe("Frames", json!({"keep": true})).await.unwrap();
        assert!(first.get("settled").is_none(), "{first}");
        let after = observe("Frames", json!({"settle": true})).await.unwrap();
        assert_eq!(after["settled"], true, "{after}");
        {
            let shots = screenshots.lock().unwrap();
            assert_eq!(shots.kept.len(), 1);
            assert_eq!(shots.kept[0].png_bytes, frame_png(1));
            // Neither the stale frame nor the transition is returned.
            assert_eq!(shots.latest.as_ref().unwrap().png_bytes, frame_png(3));
        }

        // An action without any visible effect only costs the reaction time.
        let start = std::time::Instant::now();
        let same = observe("Frames", json!({"settle": true, "change_ms": 120})).await.unwrap();
        assert_eq!(same["settled"], true);
        assert!(start.elapsed() >= Duration::from_millis(120));
        assert!(start.elapsed() < Duration::from_millis(SETTLE_TIMEOUT_MS));

        let busy = observe("Busy", json!({"settle": true, "timeout_ms": 150})).await.unwrap();
        assert_eq!(busy["settled"], false, "{busy}");
    }

    #[tokio::test]
    async fn absent_fields_never_reach_the_script() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        let result = rt
            .eval(
                "var app = await cua.getApp('DemoApp'); nodeRepl.write(await app.getAXState()); nodeRepl.write(await app.click(0));",
                None,
            )
            .await
            .unwrap();
        let text = format_cua_result_text(&result, true).unwrap();
        assert!(text.contains("\"delivered\":true"), "{text}");
        assert!(!text.contains("null"), "{text}");
        assert!(!result.as_object().unwrap().contains_key("screenshot_path"), "{result}");
    }

    #[tokio::test]
    async fn chromium_hint_replaces_generic_fallback_only_for_no_controls() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        for app in ["ChromeEmpty", "OtherEmpty"] {
            let result = rt
                .handler
                .observe(json!({"app":app,"include_ax":true,"include_screenshot":false}))
                .await
                .unwrap();
            assert_eq!(result["has_screenshot"], true);
            let notes = result["notes"].as_array().unwrap();
            assert_eq!(
                notes.iter().any(|n| n == NO_CONTROLS_NOTE),
                app == "OtherEmpty"
            );
            assert_eq!(
                notes.iter().any(|n| n == CHROMIUM_AX_HINT),
                app == "ChromeEmpty"
            );
        }
        let search = rt.eval("var chrome = await cua.getApp('ChromeEmpty'); await chrome.findElements('button');", None).await.unwrap();
        assert_eq!(search["output"], json!([CHROMIUM_AX_HINT]));
        let typed = rt
            .eval("await chrome.pressKey('Enter');", None)
            .await
            .unwrap();
        let text = format_cua_result_text(&typed, false).unwrap();
        assert!(text.contains(CHROMIUM_AX_HINT), "{text}");
        assert!(typed.get("screenshot_path").is_none());
    }

    #[tokio::test]
    async fn input_without_a_look_reports_the_controls_and_attaches_no_image() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        let run = |code: &'static str| rt.eval(code, None);
        let typed = run("var app = await cua.getApp('AxOnly'); await app.typeText('hi');")
            .await
            .unwrap();
        let text = format_cua_result_text(&typed, true).unwrap();
        assert!(text.contains("[Window after the last input:"), "{text}");
        assert!(text.contains("button"), "{text}");
        assert!(!text.contains("sensitive fixture"));
        assert!(typed.get("screenshot_path").is_none(), "{typed}");
        // The second report only says what changed since the first.
        let again = run("await app.pressKey('Enter');").await.unwrap();
        let again = again["after_input"].as_str().unwrap().to_owned();
        assert!(again.contains("no accessibility tree changes"), "{again}");
        // A script that looks itself, or sends no input, gets no report.
        for code in ["await app.click(0); await app.getAXState();", "return 1"] {
            let looked = run(code).await.unwrap();
            assert!(looked.get("after_input").is_none(), "{looked}");
        }
        // Nothing is captured while a filled password may still be readable.
        VAULT_FILLED.store(true, Ordering::Relaxed);
        let hidden = run("await app.pressKey('Enter');").await.unwrap();
        assert!(hidden.get("after_input").is_none(), "{hidden}");
    }

    #[tokio::test]
    async fn after_input_checks_the_exact_bound_window_before_reporting_closure() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        for (app, id, expected) in [
            ("Gone", ":2/42/0x2", "window_closed"),
            ("BadWindow", ":2/42/0x2", "window_closed"),
            ("Gone", ":2/42/0x1", "target not found"),
            ("Gone", ":2/43/0x2", "target not found"),
            ("Gone", "0x2", "target not found"),
        ] {
            let res = rt
                .eval(
                    &format!(
                        "await (await cua.getApp('{app}', {{windowId:'{id}'}})).pressKey('Enter')"
                    ),
                    None,
                )
                .await
                .unwrap();
            assert!(
                res["after_input"]
                    .as_str()
                    .is_some_and(|s| s.contains(expected)),
                "{res}"
            );
        }
    }

    #[test]
    fn kept_screenshots_are_listed_before_the_current_one() {
        let text = format_cua_result_text(
            &json!({"output": [], "kept_screenshot_paths": ["/a.png", "/b.png"], "screenshot_path": "/c.png"}),
            true,
        );
        assert_eq!(text.unwrap(), "[screenshot: /a.png]\n[screenshot: /b.png]\n[screenshot: /c.png]");
    }

    #[async_trait]
    impl PlatformBackend for StubBackend {
        fn platform_name(&self) -> &'static str {
            "stub"
        }
        async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
            Ok(vec![AppSummary {
                name: "DemoApp".into(),
                pid: 42,
                bundle_id: None,
                process_name: Some("demo".into()),
                window_count: 1,
            }])
        }
        async fn list_windows(&self, app: &str) -> CuaResult<Vec<WindowSummary>> {
            if app == "43" {
                return Err(deepseek_code_computer_use::CuaError::Platform(
                    "X11 unavailable".into(),
                ));
            }
            Ok(vec![WindowSummary {
                window_id: if app == "42" { ":2/42/0x1" } else { "0x1" }.into(),
                title: format!("{app} Window"),
                pid: 42,
                app_name: app.into(),
                bounds: Rect { x: 0, y: 0, width: 800, height: 600 },
                minimized: false,
                focused: true,
                layer: None,
            }])
        }
        async fn get_app_state(&self, req: &ObserveRequest) -> CuaResult<AppSnapshot> {
            use deepseek_code_computer_use::CuaError;
            if req.app == "Gone" {
                return Err(CuaError::NotFound("gone".into()));
            }
            if req.app == "BadWindow" {
                return Err(CuaError::Platform(
                    "X11: X11 error X11Error { error_kind: Window }".into(),
                ));
            }
            if req.app == "Combined" {
                assert!(
                    !(req.include_screenshot && req.include_ax),
                    "unexpected joint capture"
                );
            }
            if matches!(req.app.as_str(), "NoAX" | "AxOnly") {
                assert!(!req.include_screenshot, "unexpected implicit screenshot");
            }
            let empty = matches!(req.app.as_str(), "ChromeEmpty" | "OtherEmpty");
            let no_ax = req.app == "NoAX" || empty;
            Ok(AppSnapshot {
                app: req.app.clone(),
                pid: 42,
                window_id: "0x1".into(),
                window_title: "DemoApp Window".into(),
                window_bounds: Rect {
                    x: 0,
                    y: 0,
                    width: if req.app == "Resized" && req.include_ax {
                        700
                    } else {
                        800
                    },
                    height: 600,
                },
                include_ax: req.include_ax,
                include_screenshot: req.include_screenshot,
                tree_truncated: req.max_tree_nodes == 1,
                elements: if no_ax {
                    Vec::new()
                } else {
                    vec![ElementNode {
                        index: 0,
                        depth: 0,
                        role: "button".into(),
                        name: "OK".into(),
                        value: Some("sensitive fixture".into()),
                        automation_id: "ok-btn".into(),
                        runtime_id: "1.0".into(),
                        frame: Rect {
                            x: 10,
                            y: 10,
                            width: 80,
                            height: 30,
                        },
                        actions: vec!["Invoke".into()],
                        focused: false,
                        enabled: req.app != "Disabled",
                        editable: false,
                        is_password: true,
                    }]
                },
                rendered_tree: String::new(),
                screenshot: (req.include_screenshot
                    && !(req.app == "Recovering" && req.window_id.is_none()))
                .then(|| stub_frame(&req.app))
                .flatten(),
                notes: if empty {
                    let mut notes = vec!["ax_status:no_controls".into()];
                    if req.app == "ChromeEmpty" {
                        notes.push(CHROMIUM_AX_HINT.into());
                    }
                    notes
                } else if req.app == "Minimized" {
                    vec!["screenshot unavailable: window is unmapped or too small".into()]
                } else if req.app == "Changing"
                    || (req.app == "Recovering" && req.window_id.is_none())
                {
                    vec![
                        deepseek_code_computer_use::contract::STALE_SCREENSHOT.into(),
                        "screenshot unavailable: title changed".into(),
                    ]
                } else if no_ax {
                    vec!["ax_status:target_not_registered".into()]
                } else {
                    Vec::new()
                },
            })
        }
        async fn get_ax_tree(
            &self,
            req: &ObserveRequest,
        ) -> CuaResult<deepseek_code_computer_use::contract::StructuredSnapshot> {
            if req.app == "Slow" {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            let mut snapshot = self.get_app_state(req).await?;
            match req.app.as_str() {
                "Changing" => {
                    static FIRST: AtomicBool = AtomicBool::new(true);
                    snapshot.tree_truncated = FIRST.swap(false, Ordering::Relaxed);
                }
                "Switched" => {
                    static FIRST: AtomicBool = AtomicBool::new(true);
                    snapshot.tree_truncated = FIRST.swap(false, Ordering::Relaxed);
                    if !snapshot.tree_truncated {
                        snapshot.pid += 1;
                    }
                }
                "Partial" => snapshot.tree_truncated = true,
                _ => {}
            }
            Ok(deepseek_code_computer_use::contract::StructuredSnapshot {
                snapshot,
                nodes: vec![
                    json!({"id":"one", "index":0, "role":"button", "name":"OK", "enabled":req.app != "Disabled", "primary_action":"click"}),
                ],
                window_focused: true,
            })
        }
        async fn click(&self, _: &ClickRequest, t: Option<&ElementIdentity>, _: Option<Rect>) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: format!("clicked {:?}", t.map(|e| e.index)), note: None, snapshot: None })
        }
        async fn perform_secondary_action(&self, _: &SecondaryActionRequest, _: &ElementIdentity) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn scroll(&self, _: &ScrollRequest, _: Option<&ElementIdentity>, _: Option<Rect>) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn drag(&self, _: &DragRequest, _: Rect) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn type_text(&self, _: &TypeTextRequest) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn press_key(&self, _: &PressKeyRequest) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn set_value(&self, _: &SetValueRequest, _: &ElementIdentity) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn read_element_value(&self, _: &str, _: Option<&str>, _: &ElementIdentity) -> CuaResult<Option<String>> {
            Ok(None)
        }
    }

    #[tokio::test]
    async fn cua_repl_reports_empty_exceptions_and_ax_limits_without_replaying() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        let err = rt
            .eval("var attempts = 1; throw null;", None)
            .await
            .unwrap();
        let text = format_cua_result_text(&err, true).unwrap();
        assert!(
            text.contains("with null")
                && text.contains("cua_js_reset")
                && text.contains("Do not replay")
        );
        let ok = rt
            .eval(
                "var app = await cua.getApp('DemoApp'); return attempts;",
                None,
            )
            .await
            .unwrap();
        assert_eq!(ok["value"], 1);
        for (script, expected) in [
            ("await app.waitForAX(null)", "predicate function"),
            (
                "await app.waitForAX(() => true, {timeoutMs:140000})",
                "timeoutMs: received 140000 ms; expected an integer in 1..120000 ms",
            ),
            (
                "await app.waitForAX(() => true, {intervalMs:49})",
                "intervalMs: received 49 ms; expected an integer in 50..5000 ms",
            ),
            ("await app.activateWindow()", "bound windowId"),
            ("await app.fitWindow()", "bound windowId"),
            (
                "await (await cua.getApp('DemoApp', {windowId:'abc'})).fitWindow()",
                "fitWindow requires Linux X11",
            ),
            (
                "await (await cua.getApp('DemoApp', {windowId:'abc'})).activateWindow()",
                "window activation requires Linux X11",
            ),
        ] {
            let error = rt.eval(script, None).await.unwrap();
            let text = error["error"].as_str().unwrap();
            assert!(
                text.contains(expected) && !text.contains("cua_js_reset"),
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn cua_js_runtime_binds_app_persists_state_and_resets() {
        let session = Arc::new(CuaSession::new(Arc::new(StubBackend)));
        let rt = CuaReplRuntime::new(session).unwrap();

        let r1 = rt
            .eval(
                "var apps = await cua.listApps();\nvar app = await cua.getApp('DemoApp');\nvar st = await app.getAXState();\nnodeRepl.write(st.element_count);\nreturn apps.apps[0].name;",
                None,
            )
            .await
            .unwrap();
        assert_eq!(r1["success"], true, "{r1}");
        assert_eq!(r1["value"], "DemoApp");
        assert_eq!(r1["output"], json!(["1"]));
        assert!(format_cua_result_text(&r1, true)
            .unwrap()
            .contains("New JS runtime"));

        // Second call reuses `app` binding and cached element_index 0.
        let r2 = rt
            .eval("var res = await app.click(0); return res.delivered;", None)
            .await
            .unwrap();
        assert_eq!(r2["success"], true, "{r2}");
        assert_eq!(r2["value"], true);
        assert!(!format_cua_result_text(&r2, true)
            .unwrap()
            .contains("New JS runtime"));

        // Reset clears both JS bindings and AX snapshot cache.
        rt.reset().await.unwrap();
        let r3 = rt.eval("return typeof app;", None).await.unwrap();
        assert_eq!(r3["value"], "undefined");
        assert!(format_cua_result_text(&r3, true)
            .unwrap()
            .contains("New JS runtime"));
        let missing = rt.eval("await app.getAXState();", None).await.unwrap();
        assert!(format_cua_result_text(&missing, true)
            .unwrap()
            .contains("rebind"));
    }

    #[tokio::test]
    async fn cua_get_app_immediately_denies_password_managers() {
        let session = Arc::new(CuaSession::new(Arc::new(StubBackend)));
        let rt = CuaReplRuntime::new(session).unwrap();
        let res = rt
            .eval("await cua.getApp('1Password');", None)
            .await
            .unwrap();
        assert_eq!(res["success"], false, "{res}");
        assert_eq!(res["is_error"], true, "{res}");
        assert!(
            res["error"]
                .as_str()
                .unwrap_or_default()
                .contains("safety denial"),
            "expected safety denial error: {res}"
        );
    }

    #[tokio::test]
    async fn cua_get_app_supports_object_arg_list_windows_and_rejects_invalid_app() {
        let session = Arc::new(CuaSession::new(Arc::new(StubBackend)));
        let rt = CuaReplRuntime::new(session).unwrap();

        let ok = rt
            .eval(
                "var app = await cua.getApp({ name: 'DemoApp', windowId: 'win-1' });\nvar wins = await app.listWindows();\nreturn { app: app.app, windowId: app.windowId, winCount: wins.windows.length };",
                None,
            )
            .await
            .unwrap();
        assert_eq!(ok["success"], true, "{ok}");
        assert_eq!(
            ok["value"],
            json!({ "app": "DemoApp", "windowId": "win-1", "winCount": 1 })
        );

        let bad = rt.eval("await cua.getApp({});", None).await.unwrap();
        assert_eq!(bad["success"], false, "{bad}");
        assert!(
            bad["error"]
                .as_str()
                .unwrap_or_default()
                .contains("requires a non-empty app name string"),
            "expected TypeError for invalid getApp arg: {bad}"
        );
    }

    #[tokio::test]
    async fn cua_js_supports_plain_js_diagnostics_and_find_elements() {
        let session = Arc::new(CuaSession::new(Arc::new(StubBackend)));
        let rt = CuaReplRuntime::new(session).unwrap();

        let plain = rt
            .eval(
                "var xs = [1, 2, 3, 4]; return xs.map(x => x * x).reduce((a, b) => a + b, 0);",
                None,
            )
            .await
            .unwrap();
        assert_eq!(plain["success"], true, "{plain}");
        assert_eq!(plain["value"], 30);
        assert_eq!(plain["tool_calls"], 0);

        let diag = rt.eval("return await cua.diagnostics();", None).await.unwrap();
        assert_eq!(diag["success"], true, "{diag}");
        assert_eq!(diag["value"]["ready"], true);

        let found = rt
            .eval(
                "var app = await cua.getApp('DemoApp'); return await app.findElements('ok');",
                None,
            )
            .await
            .unwrap();
        assert_eq!(found["success"], true, "{found}");
        assert_eq!(found["value"][0]["index"], 0);
        assert_eq!(found["value"][0]["role"], "button");
        assert_eq!(found["value"][0]["enabled"], true);
        assert_eq!(found["value"][0]["actions"], json!(["Invoke"]));
        assert_eq!(found["value"][0]["frame"]["width"], 80);
        assert!(!found.to_string().contains("sensitive fixture"));

        // Second findElements call must still return full matches despite AX diffing,
        // getScreenshot() must not invalidate cached AX indexes, and sleep/setTimeout must work.
        let again = rt
            .eval(
                "await app.getScreenshot();\n\
                 await app.click(0);\n\
                 await cua.sleep(5);\n\
                 await new Promise(r => setTimeout(r, 5));\n\
                 return await app.findElements('ok');",
                None,
            )
            .await
            .unwrap();
        assert_eq!(again["success"], true, "{again}");
        assert_eq!(again["value"][0]["index"], 0);
        let stale = rt
            .eval("await app.click(0, {windowId:'other'});", None)
            .await
            .unwrap();
        assert_eq!(stale["is_error"], true);
        assert!(stale["error"].as_str().unwrap().contains("not other"));
    }

    #[tokio::test]
    async fn screenshot_click_scales_once_and_rejects_invalid_or_stale_targets() {
        #[derive(Default)]
        struct ScreenshotHost(Mutex<Vec<Value>>);

        #[async_trait]
        impl ToolCallHandler for ScreenshotHost {
            async fn call(
                &self,
                req: ToolCallRequest,
                _: Cancellation,
            ) -> std::result::Result<Value, ToolCallError> {
                let mut bounds = json!({"x":182, "y":59, "width":1150, "height":760});
                let app = req.args["app"].as_str().unwrap();
                Ok(match req.name.as_str() {
                    "__assert_app_allowed" => json!({"allowed":true}),
                    "fit_window" => {
                        assert_eq!(req.args["window_id"], "w1");
                        json!({"window_id":"w1", "bounds":bounds})
                    }
                    "get_app_state" => json!({
                        "pid":42, "window_id":"w1", "window_bounds":bounds,
                        "has_screenshot":req.args["include_screenshot"],
                        "screenshot_size":{"width":2300, "height":1520}
                    }),
                    "list_windows" => {
                        if app == "Resized" {
                            bounds["width"] = json!(950);
                        }
                        json!({"windows":[{
                            "pid":if app == "Restarted" { 43 } else { 42 },
                            "window_id":"w1", "bounds":bounds, "minimized":app == "Minimized"
                        }]})
                    }
                    "click" => {
                        self.0.lock().unwrap().push(req.args);
                        json!({"delivered":true})
                    }
                    _ => panic!("unexpected tool {}", req.name),
                })
            }
        }

        let host = Arc::new(ScreenshotHost::default());
        let repl = ReplSession::new(
            host.clone(),
            Default::default(),
            Some(CUA_PRELUDE_JS.into()),
        )
        .unwrap();
        repl.eval(
            "var app = await cua.getApp('Demo'); await app.getScreenshot();",
            None,
            Cancellation::new(),
        )
        .await
        .unwrap();
        repl.eval(
            "await app.clickScreenshot([1318,870], {width:1319,height:871,button:'right'});\n\
             await app.getAXState(); await app.clickScreenshot([900,584], {clickCount:2});",
            None,
            Cancellation::new(),
        )
        .await
        .unwrap();
        for (code, expected) in [
            ("var fresh = await cua.getApp('Demo'); await fresh.clickScreenshot([1,1])", "getScreenshot"),
            ("var bound = await cua.getApp('Demo', {windowId:'w1'}); await bound.getScreenshot(); await bound.fitWindow(); await bound.clickScreenshot([1,1])", "getScreenshot"),
            ("await app.getScreenshot(); await app.clickScreenshot([2300,0])", "inside"),
            ("await app.clickScreenshot([1,1],{width:100,height:100})", "uncropped"),
            ("await app.clickScreenshot([1,1],{windowId:'w2'})", "window changed"),
        ] {
            let err = repl.eval(code, None, Cancellation::new()).await.unwrap_err();
            assert!(err.to_string().contains(expected), "{err}");
        }
        for name in ["Resized", "Restarted", "Minimized"] {
            let code = format!("var stale = await cua.getApp('{name}'); await stale.getScreenshot(); await stale.clickScreenshot([1,1]);");
            let err = repl
                .eval(code, None, Cancellation::new())
                .await
                .unwrap_err();
            assert!(err.to_string().contains("window changed"), "{err}");
        }
        assert_eq!(
            *host.0.lock().unwrap(),
            vec![
                json!({"app":"Demo","window_id":"w1","x":1149,"y":759,"button":"right","click_count":1}),
                json!({"app":"Demo","window_id":"w1","x":450,"y":292,"button":"left","click_count":2}),
            ]
        );
    }

    #[tokio::test]
    async fn disabled_controls_are_visible_but_not_actionable() {
        let rt = CuaReplRuntime::new(Arc::new(CuaSession::new(Arc::new(StubBackend)))).unwrap();
        let found = rt
            .eval(
                "var app = await cua.getApp('Disabled'); return await app.findElements('ok');",
                None,
            )
            .await
            .unwrap();
        assert_eq!(found["value"][0]["enabled"], false, "{found}");
        assert!(found["value"][0]["line"]
            .as_str()
            .unwrap()
            .contains(" disabled"));
        for code in [
            "await app.click(0);",
            "await app.setValue(0,'x');",
            "await app.insertText(0,'x');",
            "await app.performSecondaryAction(0,'Invoke');",
        ] {
            let result = rt.eval(code, None).await.unwrap();
            assert_eq!(result["is_error"], true, "{result}");
            assert!(result["error"].as_str().unwrap().contains("is disabled"));
        }
    }

    #[test]
    fn format_computer_control_result_text_strips_json_envelope() {
        let dispatched =
            json!({"action":"MouseClick","success":true,"warning":"Screenshot failed"});
        assert_eq!(
            format_computer_control_result_text(&dispatched, true).unwrap(),
            "MouseClick dispatched; UI change unverified. Screenshot failed"
        );
        let ok = json!({
            "action": "Screenshot",
            "duration_ms": 175,
            "error": null,
            "mime_type": "image/png",
            "screenshot_path": "/tmp/shot.png",
            "success": true
        });
        assert_eq!(
            format_computer_control_result_text(&ok, true).as_deref(),
            Some("Screenshot completed (175ms)\nscreenshot: /tmp/shot.png")
        );
        assert_eq!(
            format_computer_control_result_text(&ok, false).as_deref(),
            Some("Screenshot completed (175ms)\n[screenshot attached]")
        );

        let err = json!({
            "action": "MouseMove",
            "duration_ms": 12,
            "error": "permission denied",
            "mime_type": null,
            "screenshot_path": null,
            "success": false
        });
        assert_eq!(
            format_computer_control_result_text(&err, false).as_deref(),
            Some("Error (MouseMove): permission denied")
        );
    }

    #[test]
    fn cua_tools_are_on_demand_by_default() {
        let defs = definitions();
        assert_eq!(defs.len(), 2);
        for d in defs {
            let loading = crate::services::customization::default_loading(&d.name);
            assert!(!loading.enabled, "{} should not be eagerly enabled", d.name);
            assert!(loading.on_demand, "{} should be on_demand by default", d.name);
        }
    }
}
