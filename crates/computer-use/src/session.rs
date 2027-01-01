//! Session-scoped Computer Use state, snapshot cache, element identity verification,
//! and unified JSON tool dispatcher.

use crate::contract::{
    diff_ax_tree, is_denied_password_manager, render_ax_tree, shown_value, truncate_text,
    validate_png_dimensions,
    ActionOutcome, AppSnapshot, AppSummary, ClickRequest, CuaError, CuaResult, DragRequest,
    ElementIdentity, MouseButton, ObserveRequest, PlatformBackend, PressKeyRequest, Rect,
    ScreenshotPayload, ScrollDirection, ScrollRequest, SecondaryActionRequest, SetValueRequest,
    TextLimit, TypeTextRequest, WindowSummary, DEFAULT_MAX_TREE_DEPTH, DEFAULT_MAX_TREE_NODES,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const SET_VALUE_VERIFY_TIMEOUT: Duration = Duration::from_millis(600);
const SET_VALUE_VERIFY_POLL: Duration = Duration::from_millis(60);

#[derive(Debug, Clone)]
struct CachedSnapshot {
    window_id: String,
    explicit_window: bool,
    window_bounds: Rect,
    has_ax: bool,
    elements: HashMap<usize, (ElementIdentity, bool)>,
    last_rendered_tree: Option<String>,
}

/// The dispatch name of `computer_control` actions, also a helper capability.
pub const GLOBAL_CONTROL: &str = "global_control";

#[derive(Debug, Clone)]
pub struct ToolDispatchResult {
    pub value: Value,
    pub screenshot: Option<ScreenshotPayload>,
}

pub struct CuaSession {
    backend: Arc<dyn PlatformBackend>,
    cache: Mutex<HashMap<String, CachedSnapshot>>,
    delegate_to_helper: bool,
}

impl CuaSession {
    pub fn new(backend: Arc<dyn PlatformBackend>) -> Self {
        Self {
            backend,
            cache: Mutex::new(HashMap::new()),
            delegate_to_helper: false,
        }
    }

    pub fn new_with_helper_delegation(backend: Arc<dyn PlatformBackend>) -> Self {
        Self {
            backend,
            cache: Mutex::new(HashMap::new()),
            delegate_to_helper: true,
        }
    }

    pub fn platform_name(&self) -> &'static str {
        self.backend.platform_name()
    }

    pub async fn reset(&self) {
        #[cfg(unix)]
        if self.delegate_to_helper {
            let _ = crate::ipc::try_reset_via_helper(&crate::ipc::default_socket_path()).await;
        }
        self.reset_local().await;
    }

    pub async fn reset_local(&self) {
        self.cache.lock().await.clear();
        let _ = self.backend.close_desktop(true).await;
    }

    fn cache_key(app: &str) -> String {
        app.trim().to_ascii_lowercase()
    }

    fn check_safety(app: &str) -> CuaResult<()> {
        if is_denied_password_manager(app) {
            return Err(CuaError::SafetyDenied(format!(
                "refusing to observe or interact with password manager '{app}'"
            )));
        }
        Ok(())
    }

    pub async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
        let apps = self.backend.list_apps().await?;
        Ok(apps
            .into_iter()
            .filter(|a| {
                !is_denied_password_manager(&a.name)
                    && !a
                        .bundle_id
                        .as_deref()
                        .is_some_and(is_denied_password_manager)
                    && !a
                        .process_name
                        .as_deref()
                        .is_some_and(is_denied_password_manager)
            })
            .collect())
    }

    pub async fn list_windows(&self, app: &str) -> CuaResult<Vec<WindowSummary>> {
        if app.trim().is_empty() {
            return Err(CuaError::InvalidArgument("app is required".into()));
        }
        Self::check_safety(app)?;
        self.backend.list_windows(app).await
    }

    pub async fn get_app_state(&self, req: ObserveRequest) -> CuaResult<AppSnapshot> {
        self.get_app_state_with_options(req, true).await
    }

    pub async fn get_app_state_with_options(
        &self,
        req: ObserveRequest,
        disable_diffing: bool,
    ) -> CuaResult<AppSnapshot> {
        req.validate()?;
        Self::check_safety(&req.app)?;

        let snapshot = self.backend.get_app_state(&req).await?;
        self.cache_snapshot(req, snapshot, disable_diffing, false)
            .await
    }

    async fn cache_snapshot(
        &self,
        req: ObserveRequest,
        mut snapshot: AppSnapshot,
        disable_diffing: bool,
        structured: bool,
    ) -> CuaResult<AppSnapshot> {
        if is_denied_password_manager(&snapshot.app)
            || is_denied_password_manager(&snapshot.window_title)
        {
            return Err(CuaError::SafetyDenied(format!(
                "resolved window '{}' belongs to a protected password manager",
                snapshot.window_title
            )));
        }

        if let Some(shot) = &snapshot.screenshot {
            let result = if snapshot.notes.iter().any(|n| n.starts_with("X11 menu:")) {
                crate::contract::validate_capture(&shot.png_bytes, true)
            } else {
                validate_png_dimensions(&shot.png_bytes)
            };
            if let Err(err) = result {
                snapshot.notes.push(format!("screenshot omitted: {err}"));
                snapshot.screenshot = None;
            }
        }

        if !structured
            && snapshot.include_ax
            && snapshot.rendered_tree.is_empty()
            && !snapshot.elements.is_empty()
        {
            snapshot.rendered_tree =
                render_ax_tree(&snapshot.elements, req.text_limit, snapshot.tree_truncated);
        }

        let key = Self::cache_key(&req.app);
        let mut cache = self.cache.lock().await;
        if req.include_ax {
            let full_tree = snapshot.rendered_tree.clone();
            if !disable_diffing {
                if let Some(prev) = cache
                    .get(&key)
                    .filter(|c| c.has_ax && c.window_id == snapshot.window_id)
                    .and_then(|c| c.last_rendered_tree.as_deref())
                {
                    snapshot.rendered_tree = diff_ax_tree(prev, &full_tree);
                    snapshot.notes.push(
                        "AX tree diffed against previous snapshot (pass disable_diffing: true for full tree)".into(),
                    );
                }
            }
            let elements = snapshot
                .elements
                .iter()
                .map(|node| (node.index, (node.identity(), node.enabled)))
                .collect();
            cache.insert(
                key,
                CachedSnapshot {
                    window_id: snapshot.window_id.clone(),
                    explicit_window: req.window_id.is_some(),
                    window_bounds: snapshot.window_bounds,
                    has_ax: true,
                    elements,
                    last_rendered_tree: (!structured).then_some(full_tree),
                },
            );
        } else {
            // Preserve prior AX element indexes if this screenshot is for the
            // same window so `getScreenshot()` does not force another AX walk.
            let preserve_existing = cache
                .get(&key)
                .is_some_and(|prev| prev.has_ax && prev.window_id == snapshot.window_id);
            if preserve_existing {
                if let Some(prev) = cache.get_mut(&key) {
                    prev.window_bounds = snapshot.window_bounds;
                }
            } else {
                cache.insert(
                    key,
                    CachedSnapshot {
                        window_id: snapshot.window_id.clone(),
                        explicit_window: req.window_id.is_some(),
                        window_bounds: snapshot.window_bounds,
                        has_ax: false,
                        elements: HashMap::new(),
                        last_rendered_tree: None,
                    },
                );
            }
        }
        Ok(snapshot)
    }

    async fn resolve_cached_element(
        &self,
        app: &str,
        element_index: usize,
        window_id: Option<&str>,
    ) -> CuaResult<(ElementIdentity, String, Rect)> {
        let cache = self.cache.lock().await;
        let key = Self::cache_key(app);
        let entry = cache.get(&key).ok_or_else(|| {
            CuaError::StaleElement(format!(
                "no active snapshot for '{app}'; call get_app_state first"
            ))
        })?;
        if !entry.has_ax {
            return Err(CuaError::StaleElement(format!(
                "only a screenshot is cached for '{app}' window {}; call getAXState() or get_app_state with include_ax=true", entry.window_id
            )));
        }
        if self.platform_name() == "linux" && entry.explicit_window && window_id.is_none() {
            return Err(CuaError::StaleElement(
                "specify the observed windowId for this element".into(),
            ));
        }
        if let Some(id) = window_id.filter(|id| *id != entry.window_id) {
            return Err(CuaError::StaleElement(format!(
                "indexes for '{app}' belong to window {}, not {id}; refresh the target window's AX tree", entry.window_id
            )));
        }
        let (identity, enabled) = entry.elements.get(&element_index).cloned().ok_or_else(|| {
            CuaError::StaleElement(format!(
                "element_index {element_index} not found in latest snapshot for '{app}'"
            ))
        })?;
        if !enabled {
            return Err(CuaError::InvalidArgument(format!(
                "element_index {element_index} is disabled; refresh the AX tree if the UI changed"
            )));
        }
        Ok((identity, entry.window_id.clone(), entry.window_bounds))
    }

    async fn cached_window(&self, app: &str) -> Option<(String, Rect)> {
        let cache = self.cache.lock().await;
        cache
            .get(&Self::cache_key(app))
            .map(|c| (c.window_id.clone(), c.window_bounds))
    }

    async fn pointer_window(
        &self,
        app: &str,
        id: Option<&str>,
    ) -> CuaResult<Option<(String, Rect)>> {
        if self.platform_name() != "linux" {
            return Ok(self.cached_window(app).await);
        }
        let cache = self.cache.lock().await;
        let Some(entry) = cache.get(&Self::cache_key(app)) else {
            return Ok(None);
        };
        if entry.explicit_window && id.is_none() {
            return Err(CuaError::StaleElement(
                "specify the observed windowId for pointer input".into(),
            ));
        }
        // Never pair an explicit XID with another window's cached geometry.
        Ok(id
            .is_none_or(|id| id == entry.window_id)
            .then(|| (entry.window_id.clone(), entry.window_bounds)))
    }

    async fn invalidate_app(&self, app: &str) {
        self.cache.lock().await.remove(&Self::cache_key(app));
    }

    pub async fn click(&self, mut req: ClickRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        if req.element_index.is_none() && (req.x.is_none() || req.y.is_none()) {
            return Err(CuaError::InvalidArgument(
                "click requires either element_index or both x and y".into(),
            ));
        }

        let (target, cached_win_id, cached_bounds) = if let Some(idx) = req.element_index {
            let (id, wid, bounds) = self
                .resolve_cached_element(&req.app, idx, req.window_id.as_deref())
                .await?;
            (Some(id), Some(wid), Some(bounds))
        } else {
            let cached = self
                .pointer_window(&req.app, req.window_id.as_deref())
                .await?;
            (
                None,
                cached.as_ref().map(|c| c.0.clone()),
                cached.map(|c| c.1),
            )
        };

        if req.window_id.is_none() {
            req.window_id = cached_win_id;
        }

        let res = self
            .backend
            .click(&req, target.as_ref(), cached_bounds)
            .await;
        if matches!(res, Err(CuaError::UncertainDelivery(_))) {
            self.invalidate_app(&req.app).await;
        }
        res
    }

    pub async fn perform_secondary_action(
        &self,
        mut req: SecondaryActionRequest,
    ) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        if req.action.trim().is_empty() {
            return Err(CuaError::InvalidArgument("action is required".into()));
        }
        let (target, wid, _) = self
            .resolve_cached_element(&req.app, req.element_index, req.window_id.as_deref())
            .await?;
        if req.window_id.is_none() {
            req.window_id = Some(wid);
        }
        let res = self.backend.perform_secondary_action(&req, &target).await;
        if matches!(res, Err(CuaError::UncertainDelivery(_))) {
            self.invalidate_app(&req.app).await;
        }
        res
    }

    pub async fn scroll(&self, mut req: ScrollRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        if !req.pages.is_finite() || req.pages <= 0.0 {
            return Err(CuaError::InvalidArgument(
                "pages must be a finite positive number".into(),
            ));
        }
        let (target, cached_win_id, cached_bounds) = if let Some(idx) = req.element_index {
            let (id, wid, bounds) = self
                .resolve_cached_element(&req.app, idx, req.window_id.as_deref())
                .await?;
            (Some(id), Some(wid), Some(bounds))
        } else {
            let cached = self
                .pointer_window(&req.app, req.window_id.as_deref())
                .await?;
            (
                None,
                cached.as_ref().map(|c| c.0.clone()),
                cached.map(|c| c.1),
            )
        };
        if req.window_id.is_none() {
            req.window_id = cached_win_id;
        }
        self.backend
            .scroll(&req, target.as_ref(), cached_bounds)
            .await
    }

    pub async fn drag(&self, mut req: DragRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        let (wid, bounds) = match self
            .pointer_window(&req.app, req.window_id.as_deref())
            .await?
        {
            Some(pair) => pair,
            None => {
                let snap = self
                    .get_app_state(ObserveRequest {
                        app: req.app.clone(),
                        window_id: req.window_id.clone(),
                        include_ax: false,
                        include_screenshot: true,
                        max_tree_nodes: DEFAULT_MAX_TREE_NODES,
                        max_tree_depth: DEFAULT_MAX_TREE_DEPTH,
                        text_limit: TextLimit::default(),
                    })
                    .await?;
                (snap.window_id, snap.window_bounds)
            }
        };
        if req.window_id.is_none() {
            req.window_id = Some(wid);
        }
        self.backend.drag(&req, bounds).await
    }

    pub async fn type_text(&self, mut req: TypeTextRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        if req.window_id.is_none() {
            req.window_id = self.cached_window(&req.app).await.map(|c| c.0);
        }
        self.backend.type_text(&req).await
    }

    pub async fn press_key(&self, mut req: PressKeyRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        if req.key.trim().is_empty() {
            return Err(CuaError::InvalidArgument("key is required".into()));
        }
        if req.window_id.is_none() {
            req.window_id = self.cached_window(&req.app).await.map(|c| c.0);
        }
        self.backend.press_key(&req).await
    }

    async fn prepare_text_entry(&self, req: &mut SetValueRequest) -> CuaResult<ElementIdentity> {
        Self::check_safety(&req.app)?;
        let (target, wid, _) = self
            .resolve_cached_element(&req.app, req.element_index, req.window_id.as_deref())
            .await?;
        if target.is_password || !matches!(target.role.as_str(), "entry" | "text") {
            return Err(CuaError::SafetyDenied(
                "expected a non-password text entry".into(),
            ));
        }
        req.window_id = Some(wid);
        // Even cancelled input can leave a draft. Require a fresh observation.
        self.invalidate_app(&req.app).await;
        Ok(target)
    }

    pub async fn insert_text(&self, mut req: SetValueRequest) -> CuaResult<ActionOutcome> {
        let target = self.prepare_text_entry(&mut req).await?;
        self.backend.insert_text(&req, &target).await
    }

    pub async fn paste_text(&self, mut req: SetValueRequest) -> CuaResult<ActionOutcome> {
        let target = self.prepare_text_entry(&mut req).await?;
        self.backend.paste_text(&req, &target).await
    }

    pub async fn set_value(&self, mut req: SetValueRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        let (target, wid, _) = self
            .resolve_cached_element(&req.app, req.element_index, req.window_id.as_deref())
            .await?;
        if req.window_id.is_none() {
            req.window_id = Some(wid);
        }

        let outcome = self.backend.set_value(&req, &target).await?;
        if target.is_password {
            return Ok(outcome);
        }

        // Verify written value by polling up to 600ms without rewriting.
        let deadline = Instant::now() + SET_VALUE_VERIFY_TIMEOUT;
        let mut last_seen: Option<String> = None;
        loop {
            match self
                .backend
                .read_element_value(&req.app, req.window_id.as_deref(), &target)
                .await
            {
                Ok(Some(actual)) => {
                    if actual == req.value {
                        return Ok(outcome);
                    }
                    last_seen = Some(actual);
                }
                Ok(None) => return Ok(outcome),
                Err(_) if Instant::now() < deadline => {}
                Err(err) => {
                    return Err(CuaError::VerificationFailed(format!(
                        "set_value write accepted, but verification read-back failed ({err}); observe again before retrying"
                    )));
                }
            }
            if Instant::now() >= deadline {
                return Err(CuaError::VerificationFailed(format!(
                    "set_value verification mismatch: expected {:?}, observed {:?}; observe again before retrying",
                    req.value, last_seen
                )));
            }
            tokio::time::sleep(SET_VALUE_VERIFY_POLL).await;
        }
    }

    /// Polls lightweight AX-only state (`include_screenshot: false`) until the tree
    /// holds steady for `settle_ms` or `timeout_ms` expires.
    pub async fn wait_for_settled_state(
        &self,
        app: &str,
        window_id: Option<String>,
        settle_ms: u64,
        timeout_ms: u64,
    ) -> CuaResult<AppSnapshot> {
        let settle = Duration::from_millis(settle_ms.max(50));
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100));
        let mut last_tree: Option<String> = None;
        let mut stable_since = Instant::now();

        loop {
            let snap = self
                .get_app_state(ObserveRequest {
                    app: app.to_string(),
                    window_id: window_id.clone(),
                    include_ax: true,
                    include_screenshot: false,
                    max_tree_nodes: DEFAULT_MAX_TREE_NODES,
                    max_tree_depth: DEFAULT_MAX_TREE_DEPTH,
                    text_limit: TextLimit::default(),
                })
                .await?;
            if last_tree.as_deref() == Some(snap.rendered_tree.as_str()) {
                if stable_since.elapsed() >= settle {
                    return Ok(snap);
                }
            } else {
                last_tree = Some(snap.rendered_tree.clone());
                stable_since = Instant::now();
            }
            if Instant::now() >= deadline {
                return Ok(snap);
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    /// Unified JSON tool dispatcher shared by QuickJS (`cua_js`), CLI (`dcl cua call`),
    /// and stdio MCP (`dcl cua mcp`).
    pub async fn dispatch_tool(
        &self,
        name: &str,
        args: &Value,
    ) -> CuaResult<ToolDispatchResult> {
        #[cfg(unix)]
        if self.delegate_to_helper {
            if let Some(res) =
                crate::ipc::try_dispatch_via_helper(&crate::ipc::default_socket_path(), name, args)
                    .await
            {
                return res;
            }
        }
        self.dispatch_tool_local(name, args).await
    }

    /// Executes a tool directly against this process's local `PlatformBackend`.
    pub async fn dispatch_tool_local(
        &self,
        name: &str,
        args: &Value,
    ) -> CuaResult<ToolDispatchResult> {
        if self.platform_name() == "linux"
            && args
                .get("window_id")
                .is_some_and(|v| v.as_str().is_none_or(|id| id.trim().is_empty()))
        {
            return Err(CuaError::InvalidArgument(
                "window_id must be a non-empty string".into(),
            ));
        }
        match name {
            "list_apps" => {
                let apps = self.list_apps().await?;
                Ok(ToolDispatchResult {
                    value: json!({ "platform": self.platform_name(), "apps": apps }),
                    screenshot: None,
                })
            }
            "list_windows" => {
                let app = req_str(args, "app")?;
                let windows = self.list_windows(app).await?;
                Ok(ToolDispatchResult {
                    value: json!({ "app": app, "windows": windows }),
                    screenshot: None,
                })
            }
            "activate_window" | "fit_window" => {
                let app = req_str(args, "app")?;
                let id = req_str(args, "window_id")?;
                if app.trim().is_empty() || id.trim().is_empty() {
                    return Err(CuaError::InvalidArgument(
                        "app and window_id are required".into(),
                    ));
                }
                Self::check_safety(app)?;
                self.invalidate_app(app).await;
                if name == "fit_window" {
                    let bounds = self.backend.fit_window(app, id).await?;
                    return Ok(ToolDispatchResult {
                        value: json!({"window_id":id, "bounds":bounds}),
                        screenshot: None,
                    });
                }
                outcome_to_dispatch(self.backend.activate_window(app, id).await?)
            }
            "get_app_state" => {
                let structured = args.get("structured") == Some(&Value::Bool(true));
                let req = ObserveRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    include_ax: args
                        .get("include_ax")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    include_screenshot: args
                        .get("include_screenshot")
                        .and_then(Value::as_bool)
                        .unwrap_or(!structured),
                    max_tree_nodes: args
                        .get("max_tree_nodes")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(DEFAULT_MAX_TREE_NODES),
                    max_tree_depth: args
                        .get("max_tree_depth")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(DEFAULT_MAX_TREE_DEPTH),
                    text_limit: TextLimit::from_json(args.get("text_limit"))?,
                };
                let disable_diffing = args
                    .get("disable_diffing")
                    .or_else(|| args.get("disableDiffing"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let query = args.get("element_query").and_then(Value::as_str);
                if structured {
                    req.validate()?;
                    Self::check_safety(&req.app)?;
                    if !req.include_ax || req.include_screenshot || query.is_some() {
                        return Err(CuaError::InvalidArgument(
                            "structured requires AX only, without element_query".into(),
                        ));
                    }
                    // A failed refresh must not leave the old indexes usable.
                    self.invalidate_app(&req.app).await;
                    let read_tree = async {
                        let mut tree = self.backend.get_ax_tree(&req).await?;
                        // During a dialog transition even the second AT-SPI walk can
                        // lose children. Only waiters may resample; never cache a
                        // partial tree, retry input, or cross a window/root change.
                        if args["ax_wait"] == true {
                            for _ in 0..2 {
                                let snap = &tree.snapshot;
                                if !snap.tree_truncated
                                    || tree.nodes.is_empty()
                                    || tree.nodes.len() != snap.elements.len()
                                    || tree.nodes.len() >= req.effective_max_nodes()
                                    || snap.elements.iter().any(|n| n.depth >= req.max_tree_depth)
                                {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(60)).await;
                                let next = self.backend.get_ax_tree(&req).await?;
                                if next.snapshot.pid != snap.pid
                                    || next.snapshot.window_id != snap.window_id
                                    || next.nodes.first().and_then(|n| n.get("id"))
                                        != Some(&tree.nodes[0]["id"])
                                {
                                    return Err(CuaError::StaleElement(
                                        "AX window changed while waiting".into(),
                                    ));
                                }
                                tree = next;
                            }
                        }
                        Ok(tree)
                    };
                    // One budget covers resolution, registry discovery, traversal,
                    // any stale-window retry and the final identity check.
                    let tree = if let Some(value) = args.get("ax_timeout_ms") {
                        let ms = value
                            .as_u64()
                            .filter(|ms| (1..=120_000).contains(ms))
                            .ok_or_else(|| {
                                CuaError::InvalidArgument("AX timeout must be 1..120000 ms".into())
                            })?;
                        tokio::time::timeout(Duration::from_millis(ms), read_tree)
                            .await
                            .map_err(|_| CuaError::Platform("AX wait timed out".into()))??
                    } else {
                        read_tree.await?
                    };
                    let read = tree.nodes.len();
                    let limit = req.effective_max_nodes();
                    let reason = if read == 0 || read != tree.snapshot.elements.len() {
                        "the controls could not be described"
                    } else if !tree.snapshot.tree_truncated {
                        ""
                    } else if read >= limit {
                        "the node limit was reached; raise max_tree_nodes"
                    } else {
                        "a part is too deep (max_tree_depth), listed twice or in another program"
                    };
                    if !reason.is_empty() {
                        return Err(CuaError::Platform(format!(
                            "Incomplete structured AX tree: {read} controls read, limit {limit}; {reason}"
                        )));
                    }
                    let snap = self.cache_snapshot(req, tree.snapshot, true, true).await?;
                    let mut value = snapshot_to_json(&snap, None);
                    value.as_object_mut().unwrap().remove("rendered_tree");
                    value["nodes"] = Value::Array(tree.nodes);
                    value["window_focused"] = tree.window_focused.into();
                    value["platform"] = self.platform_name().into();
                    return Ok(ToolDispatchResult {
                        value,
                        screenshot: None,
                    });
                }
                let text_limit = req.text_limit;
                let mut snap = self
                    .get_app_state_with_options(req, disable_diffing || query.is_some())
                    .await?;
                let screenshot = snap.screenshot.take();
                let mut value = snapshot_to_json(&snap, screenshot.as_ref());
                if let Some(query) = query {
                    // Match only the already limited, password-safe display text.
                    let query = query.trim().to_lowercase();
                    value["matches"] = snap
                        .elements
                        .iter()
                        .zip(snap.rendered_tree.lines())
                        .filter(|(_, line)| line.to_lowercase().contains(&query))
                        .map(|(node, line)| {
                            json!({
                                "index": node.index, "role": node.role, "line": line.trim(),
                                "name": truncate_text(&node.name, text_limit),
                                "value": shown_value(node, text_limit), "focused": node.focused,
                                "enabled": node.enabled, "editable": node.editable,
                                "frame": node.frame, "actions": node.actions,
                            })
                        })
                        .collect();
                }
                Ok(ToolDispatchResult { value, screenshot })
            }
            "click" => {
                let button = match args.get("button").and_then(Value::as_str) {
                    None | Some("left") => MouseButton::Left,
                    Some("right") => MouseButton::Right,
                    Some("middle") => MouseButton::Middle,
                    Some(other) => {
                        return Err(CuaError::InvalidArgument(format!(
                            "unknown mouse button '{other}'"
                        )))
                    }
                };
                let req = ClickRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    element_index: opt_usize(args, "element_index")?,
                    x: opt_i32(args, "x")?,
                    y: opt_i32(args, "y")?,
                    button,
                    click_count: args
                        .get("click_count")
                        .and_then(Value::as_u64)
                        .unwrap_or(1) as u32,
                };
                outcome_to_dispatch(self.click(req).await?)
            }
            "perform_secondary_action" => {
                let req = SecondaryActionRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    element_index: req_usize(args, "element_index")?,
                    action: req_str(args, "action")?.to_string(),
                };
                outcome_to_dispatch(self.perform_secondary_action(req).await?)
            }
            "scroll" => {
                let direction = match req_str(args, "direction")? {
                    "up" => ScrollDirection::Up,
                    "down" => ScrollDirection::Down,
                    "left" => ScrollDirection::Left,
                    "right" => ScrollDirection::Right,
                    other => {
                        return Err(CuaError::InvalidArgument(format!(
                            "unknown scroll direction '{other}'"
                        )))
                    }
                };
                let req = ScrollRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    element_index: opt_usize(args, "element_index")?,
                    x: opt_i32(args, "x")?,
                    y: opt_i32(args, "y")?,
                    direction,
                    pages: args.get("pages").and_then(Value::as_f64).unwrap_or(1.0),
                };
                outcome_to_dispatch(self.scroll(req).await?)
            }
            "drag" => {
                let req = DragRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    from_x: req_i32(args, "from_x")?,
                    from_y: req_i32(args, "from_y")?,
                    to_x: req_i32(args, "to_x")?,
                    to_y: req_i32(args, "to_y")?,
                };
                outcome_to_dispatch(self.drag(req).await?)
            }
            "open_url" => {
                let app = req_str(args, "app")?;
                Self::check_safety(app)?;
                let id = opt_str(args, "window_id");
                let url = req_str(args, "url")?;
                self.invalidate_app(app).await;
                let window = self.backend.open_url(app, id.as_deref(), url).await?;
                Ok(ToolDispatchResult {
                    value: json!({"delivered":true, "window_id":window}),
                    screenshot: None,
                })
            }
            "type_text" => {
                let req = TypeTextRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    text: req_str(args, "text")?.to_string(),
                };
                outcome_to_dispatch(self.type_text(req).await?)
            }
            "press_key" => {
                let req = PressKeyRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    key: req_str(args, "key")?.to_string(),
                };
                outcome_to_dispatch(self.press_key(req).await?)
            }
            "set_value" | "insert_text" | "paste_text" => {
                let req = SetValueRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    element_index: req_usize(args, "element_index")?,
                    value: req_str(args, "value")?.to_string(),
                };
                outcome_to_dispatch(match name {
                    "insert_text" => self.insert_text(req).await?,
                    "paste_text" => self.paste_text(req).await?,
                    _ => self.set_value(req).await?,
                })
            }
            "wait_for_settled_state" => {
                let app = req_str(args, "app")?;
                let window_id = opt_str(args, "window_id");
                let settle_ms = args
                    .get("settle_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(150);
                let timeout_ms = args
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(2000);
                let snap = self
                    .wait_for_settled_state(app, window_id, settle_ms, timeout_ms)
                    .await?;
                Ok(ToolDispatchResult {
                    value: snapshot_to_json(&snap, None),
                    screenshot: None,
                })
            }
            "create_desktop" => {
                let name = opt_str(args, "name");
                let info = self.backend.create_desktop(name.as_deref()).await?;
                self.cache.lock().await.clear();
                Ok(ToolDispatchResult {
                    value: serde_json::to_value(info).unwrap_or_else(|_| json!({})),
                    screenshot: None,
                })
            }
            "launch_in_desktop" => {
                let command = req_str(args, "command")?;
                Self::check_safety(command)?;
                let cmd_args: Vec<String> = args
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let launched = self.backend.launch_in_desktop(command, &cmd_args).await?;
                Ok(ToolDispatchResult {
                    value: serde_json::to_value(launched).unwrap_or_else(|_| json!({})),
                    screenshot: None,
                })
            }
            "close_desktop" => {
                let terminate = args
                    .get("terminate_processes")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let outcome = self.backend.close_desktop(terminate).await?;
                self.cache.lock().await.clear();
                Ok(ToolDispatchResult {
                    value: serde_json::to_value(outcome).unwrap_or_else(|_| json!({})),
                    screenshot: None,
                })
            }
            "diagnostics" | "check_permissions" => {
                let report = self.backend.diagnostics().await?;
                Ok(ToolDispatchResult {
                    value: report,
                    screenshot: None,
                })
            }
            GLOBAL_CONTROL => {
                let action = serde_json::from_value(args.clone())
                    .map_err(|e| CuaError::InvalidArgument(e.to_string()))?;
                let screenshot = self.backend.global_control(&action).await?;
                Ok(ToolDispatchResult {
                    value: json!({ "success": true }),
                    screenshot,
                })
            }
            "request_permission" => {
                let kind = args
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("accessibility");
                let report = self.backend.request_permission(kind).await?;
                Ok(ToolDispatchResult {
                    value: report,
                    screenshot: None,
                })
            }
            other => Err(CuaError::InvalidArgument(format!(
                "unknown computer-use tool '{other}'"
            ))),
        }
    }
}

fn outcome_to_dispatch(mut outcome: ActionOutcome) -> CuaResult<ToolDispatchResult> {
    let screenshot = outcome
        .snapshot
        .as_mut()
        .and_then(|snap| snap.screenshot.take());
    let snap_json = outcome
        .snapshot
        .as_ref()
        .map(|s| snapshot_to_json(s, screenshot.as_ref()));
    Ok(ToolDispatchResult {
        value: json!({
            "delivered": outcome.delivered,
            "summary": outcome.summary,
            "note": outcome.note,
            "snapshot": snap_json,
        }),
        screenshot,
    })
}

fn snapshot_to_json(snap: &AppSnapshot, screenshot: Option<&ScreenshotPayload>) -> Value {
    let mut value = json!({
        "app": snap.app,
        "pid": snap.pid,
        "window_id": snap.window_id,
        "window_title": snap.window_title,
        "window_bounds": snap.window_bounds,
        "include_ax": snap.include_ax,
        "include_screenshot": snap.include_screenshot,
        "has_screenshot": screenshot.is_some(),
        "screenshot_size": screenshot.map(|s| json!({ "width": s.width, "height": s.height })),
        "tree_truncated": snap.tree_truncated,
        "element_count": snap.elements.len(),
        "rendered_tree": snap.rendered_tree,
        "notes": snap.notes,
    });
    if snap.include_ax {
        let status = if snap.tree_truncated {
            "truncated"
        } else if snap.elements.is_empty() {
            snap.notes
                .iter()
                .find_map(|n| n.strip_prefix("ax_status:"))
                .unwrap_or("unavailable")
        } else {
            "ok"
        };
        value["ax_status"] = json!(status);
    }
    value
}

fn req_str<'a>(args: &'a Value, key: &str) -> CuaResult<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| CuaError::InvalidArgument(format!("'{key}' string is required")))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(ToOwned::to_owned)
}

fn opt_usize(args: &Value, key: &str) -> CuaResult<Option<usize>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(|v| Some(v as usize))
            .ok_or_else(|| CuaError::InvalidArgument(format!("'{key}' must be a non-negative integer"))),
        Some(Value::String(s)) => s
            .parse::<usize>()
            .map(Some)
            .map_err(|_| CuaError::InvalidArgument(format!("'{key}' must be a non-negative integer"))),
        Some(_) => Err(CuaError::InvalidArgument(format!(
            "'{key}' must be a non-negative integer"
        ))),
    }
}

fn req_usize(args: &Value, key: &str) -> CuaResult<usize> {
    opt_usize(args, key)?
        .ok_or_else(|| CuaError::InvalidArgument(format!("'{key}' integer is required")))
}

fn opt_i32(args: &Value, key: &str) -> CuaResult<Option<i32>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| CuaError::InvalidArgument(format!("'{key}' must be an integer"))),
        Some(_) => Err(CuaError::InvalidArgument(format!("'{key}' must be an integer"))),
    }
}

fn req_i32(args: &Value, key: &str) -> CuaResult<i32> {
    opt_i32(args, key)?
        .ok_or_else(|| CuaError::InvalidArgument(format!("'{key}' integer is required")))
}
