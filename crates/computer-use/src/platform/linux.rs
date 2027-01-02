//! Linux Computer Use: one local X11 display per backend, AT-SPI2 per process/window.

mod ax;
mod secure;
mod x11;

use crate::contract::{
    render_ax_tree, ActionOutcome, AppSnapshot, AppSummary, ClickRequest, CuaError, CuaResult,
    DesktopCloseOutcome, DragRequest, ElementIdentity, MouseButton, ObserveRequest,
    PlatformBackend, PressKeyRequest, Rect, ScrollDirection, ScrollRequest, SecondaryActionRequest,
    SetValueRequest, StructuredSnapshot, TypeTextRequest, WindowSummary,
};
use async_trait::async_trait;
pub use secure::{fill_secure_field, fill_secure_field_with_submit, SecretText, SecureFill, SecureTarget};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;
use x11::{CaptureCache, PointerAction, X11WindowInfo, X11};

#[derive(Clone)]
pub struct LinuxBackend {
    display: Option<String>,
    capture: CaptureCache,
}

impl LinuxBackend {
    pub fn new() -> Self {
        Self {
            display: std::env::var("DISPLAY").ok(),
            capture: CaptureCache::default(),
        }
    }

    pub fn for_display(display: &str) -> CuaResult<Self> {
        validate_display(display)?;
        Ok(Self {
            display: Some(display.to_owned()),
            capture: CaptureCache::default(),
        })
    }

    pub fn display(&self) -> Option<&str> {
        self.display.as_deref()
    }

    async fn x11<T: Send + 'static>(
        &self,
        f: impl FnOnce(&X11) -> CuaResult<T> + Send + 'static,
    ) -> CuaResult<T> {
        let display = self.display.clone().ok_or_else(|| {
            CuaError::Platform(
                "DISPLAY is unset; pass a trusted local X11 display such as :77 to cua_js".into(),
            )
        })?;
        validate_display(&display)?;
        tokio::task::spawn_blocking(move || f(&X11::connect(display)?))
            .await
            .map_err(|e| CuaError::Platform(format!("X11 task failed: {e}")))?
    }

    async fn resolve(
        &self,
        app: &str,
        id: Option<&str>,
    ) -> CuaResult<(X11WindowInfo, Option<String>)> {
        let app = app.to_owned();
        let id = id.map(str::to_owned);
        self.x11(move |x| {
            Ok((
                x.resolve_x11_window(&app, id.as_deref())?,
                x.atspi_address(),
            ))
        })
        .await
    }

    async fn element(
        &self,
        app: &str,
        id: Option<&str>,
        target: &ElementIdentity,
    ) -> CuaResult<ax::Target> {
        let (win, addr) = self.resolve(app, id).await?;
        ax::verify(&win, addr.as_deref(), target).await
    }

    async fn pointer(
        &self,
        app: &str,
        id: Option<&str>,
        bounds: Option<Rect>,
        action: PointerAction,
    ) -> CuaResult<ActionOutcome> {
        let app = app.to_owned();
        let id = id.map(str::to_owned);
        self.x11(move |x| {
            x.pointer(&app, id.as_deref(), bounds, action)?;
            Ok(x.input_feedback("sent guarded X11 XTEST pointer input", &app))
        })
        .await
    }
}

fn validate_display(value: &str) -> CuaResult<()> {
    let valid_number = |s: &str| s.bytes().all(|c| c.is_ascii_digit()) && s.parse::<u16>().is_ok();
    if value
        .strip_prefix(':')
        .is_some_and(|s| match s.split_once('.') {
            None => valid_number(s),
            Some((display, screen)) => valid_number(display) && valid_number(screen),
        })
    {
        Ok(())
    } else {
        Err(CuaError::InvalidArgument(
            "expected a local X11 display :N[.screen], e.g. :77".into(),
        ))
    }
}

fn chromium_window(class: &str) -> bool {
    matches!(
        class.to_ascii_lowercase().replace(' ', "-").as_str(),
        "chrome"
            | "google-chrome"
            | "google-chrome-beta"
            | "google-chrome-unstable"
            | "chromium"
            | "chromium-browser"
            | "brave-browser"
            | "microsoft-edge"
            | "vivaldi-stable"
            | "opera"
    )
}

// One observation each. A window often changes its title or size right after an
// action; reading has no effect, so the callers read once more.
impl LinuxBackend {
    async fn read_app_state(&self, req: &ObserveRequest) -> CuaResult<AppSnapshot> {
        let (win, addr) = self.resolve(&req.app, req.window_id.as_deref()).await?;
        let mut notes = Vec::new();
        let (elements, tree_truncated) = if win.menu {
            notes.push("X11 menu: use screenshot coordinates or navigation keys".into());
            (Vec::new(), false)
        } else if req.include_ax {
            match tokio::time::timeout(
                Duration::from_secs(10),
                ax::read_target(
                    &win,
                    addr.as_deref(),
                    req.effective_max_nodes(),
                    req.max_tree_depth,
                ),
            )
            .await
            {
                Ok(Ok(tree)) => tree,
                result => {
                    let (code, reason) = match result {
                        Ok(Err((code, err))) => (code, err.to_string()),
                        _ => ("ax_timeout", "timed out".into()),
                    };
                    notes.push(format!("ax_status:{code}"));
                    if code == "no_controls" && chromium_window(&win.summary.app_name) {
                        notes.push(crate::contract::CHROMIUM_AX_HINT.into());
                    } else {
                        notes.push(format!("AT-SPI2 tree unavailable: {reason}. Check AT_SPI_BUS_ADDRESS, the session bus and application accessibility bridge."));
                    }
                    (Vec::new(), false)
                }
            }
        } else {
            (Vec::new(), false)
        };
        let rendered_tree = render_ax_tree(&elements, req.text_limit, tree_truncated);
        let expected = win.clone();
        let display = self
            .x11(move |x| {
                x.recheck(&expected)?;
                Ok(x.display.clone())
            })
            .await?;
        let shot = if req.include_screenshot {
            Some(self.capture.capture(display, win.clone()).await)
        } else {
            None
        };
        let screenshot = match shot {
            Some(Err(err)) => {
                if matches!(err, CuaError::StaleElement(_)) {
                    notes.push(crate::contract::STALE_SCREENSHOT.into());
                }
                notes.push(format!("screenshot unavailable: {err}"));
                None
            }
            Some(Ok(image)) => Some(image),
            None => None,
        };
        let s = win.summary;
        Ok(AppSnapshot {
            app: s.app_name,
            pid: s.pid,
            window_id: s.window_id,
            window_title: s.title,
            window_bounds: s.bounds,
            include_ax: req.include_ax,
            include_screenshot: req.include_screenshot,
            tree_truncated,
            elements,
            rendered_tree,
            screenshot,
            notes,
        })
    }

    async fn read_ax_tree(&self, req: &ObserveRequest) -> CuaResult<StructuredSnapshot> {
        let (win, addr) = self.resolve(&req.app, req.window_id.as_deref()).await?;
        let expected = win.clone();
        let before = self.x11(move |x| x.foreground(&expected)).await?;
        let mut nodes = Vec::new();
        let tree = tokio::time::timeout(
            Duration::from_secs(10),
            ax::structured_tree(&win, addr.as_deref(), req, &mut nodes),
        )
        .await
        .map_err(|_| CuaError::Platform("structured AX timed out".into()))?;
        // A resize during the walk may make the AT-SPI root miss the old
        // bounds. Recheck X11 before treating that miss as a missing target.
        let expected = win.clone();
        let after = self
            .x11(move |x| {
                x.recheck(&expected)?;
                x.foreground(&expected)
            })
            .await?;
        let (elements, tree_truncated) = tree.map_err(|err| match err {
            CuaError::Unsupported(_) if chromium_window(&win.summary.app_name) => {
                CuaError::Unsupported(crate::contract::CHROMIUM_AX_HINT.into())
            }
            other => other,
        })?;
        let s = win.summary;
        Ok(StructuredSnapshot {
            window_focused: before && after,
            nodes,
            snapshot: AppSnapshot {
                app: s.app_name,
                pid: s.pid,
                window_id: s.window_id,
                window_title: s.title,
                window_bounds: s.bounds,
                include_ax: true,
                include_screenshot: false,
                tree_truncated,
                elements,
                rendered_tree: String::new(),
                screenshot: None,
                notes: Vec::new(),
            },
        })
    }
}

impl Default for LinuxBackend {
    fn default() -> Self {
        Self::new()
    }
}

fn delivered(summary: &str) -> ActionOutcome {
    ActionOutcome {
        delivered: true,
        summary: summary.into(),
        note: None,
        snapshot: None,
    }
}

#[async_trait]
impl PlatformBackend for LinuxBackend {
    async fn close_desktop(&self, _terminate_processes: bool) -> CuaResult<DesktopCloseOutcome> {
        self.capture.clear().await;
        Ok(DesktopCloseOutcome {
            closed: false,
            desktop_name: None,
            terminated_pids: Vec::new(),
        })
    }

    fn platform_name(&self) -> &'static str {
        "linux"
    }

    async fn diagnostics(&self) -> CuaResult<serde_json::Value> {
        let mut hints = Vec::new();
        let windows = self
            .x11(|x| Ok((x.list_x11_windows()?, x.atspi_address())))
            .await;
        let mut ax_available = None;
        let mut source = None;
        let mut matching_process = None;
        match &windows {
            Err(err) => hints.push(format!(
                "{err}. Check local display, Xauthority and EWMH window manager."
            )),
            Ok((wins, addr)) => {
                match tokio::time::timeout(
                    Duration::from_secs(3),
                    ax::registered(wins, addr.as_deref()),
                )
                .await
                {
                    Ok(Ok((registered, selected))) => {
                        ax_available = Some(true);
                        source = Some(selected);
                        matching_process = Some(registered);
                        if !registered {
                            hints.push("No matching AT-SPI2 process; check the application's accessibility bridge and AT_SPI_BUS_ADDRESS. Screenshots may still work.".into());
                        }
                    }
                    Ok(Err(err)) => {
                        ax_available = Some(false);
                        hints.push(format!(
                            "{err}; check AT_SPI_BUS_ADDRESS and the session D-Bus. Screenshots may still work."
                        ));
                    }
                    Err(_) => {
                        ax_available = Some(false);
                        hints.push("AT-SPI2 registry timed out; check AT_SPI_BUS_ADDRESS and the session D-Bus.".into());
                    }
                }
            }
        }
        Ok(
            json!({"platform":"linux", "display":self.display, "ready":windows.is_ok(),
            "x11_ready":windows.is_ok(), "atspi_bus":ax_available, "atspi_source":source,
            "atspi_matching_process":matching_process, "hints":hints}),
        )
    }

    async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
        let mut by_pid = BTreeMap::new();
        for w in self.x11(X11::list_x11_windows).await? {
            let s = w.summary;
            let entry = by_pid.entry(s.pid).or_insert_with(|| AppSummary {
                name: s.app_name.clone(),
                pid: s.pid,
                bundle_id: None,
                process_name: Some(s.app_name),
                window_count: 0,
            });
            entry.window_count += 1;
        }
        Ok(by_pid.into_values().collect())
    }

    async fn list_windows(&self, app: &str) -> CuaResult<Vec<WindowSummary>> {
        Ok(self
            .x11(X11::list_x11_windows)
            .await?
            .into_iter()
            .filter(|w| w.matches(app))
            .map(|w| w.summary)
            .collect())
    }

    async fn fit_window(&self, app: &str, id: &str) -> CuaResult<Rect> {
        let app = app.to_owned();
        let id = id.to_owned();
        self.x11(move |x| x.fit_window(&app, &id)).await
    }

    async fn activate_window(&self, app: &str, id: &str) -> CuaResult<ActionOutcome> {
        let app = app.to_owned();
        let id = id.to_owned();
        self.x11(move |x| {
            let win = x.resolve_x11_window(&app, Some(&id))?;
            // Verify the owner even if the window isn't currently focused.
            if !x.foreground(&win)? {
                x.activate(&win)?;
            }
            x.recheck(&win)?;
            let live = x.resolve_x11_window(&app, Some(&id))?;
            if !x.foreground(&live)? {
                return Err(CuaError::SafetyDenied("X11 focus not confirmed".into()));
            }
            Ok(delivered("Window activated; refresh state before input"))
        })
        .await
    }

    async fn get_app_state(&self, req: &ObserveRequest) -> CuaResult<AppSnapshot> {
        match self.read_app_state(req).await {
            Ok(state) if state.notes.iter().any(|n| n == crate::contract::STALE_SCREENSHOT) => {
                let mut retry = req.clone();
                retry.window_id = Some(state.window_id);
                self.read_app_state(&retry).await
            }
            Err(CuaError::StaleElement(_)) => self.read_app_state(req).await,
            state => state,
        }
    }

    async fn get_ax_tree(&self, req: &ObserveRequest) -> CuaResult<StructuredSnapshot> {
        // While a page loads, X11 and AT-SPI show the new window title at
        // different moments. The window is still there, so look again.
        let start = std::time::Instant::now();
        let mut stale = false;
        loop {
            match self.read_ax_tree(req).await {
                Err(CuaError::NotFound(reason))
                    if reason.starts_with(ax::TITLE_MISMATCH)
                        && start.elapsed() < Duration::from_secs(2) =>
                {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
                Err(CuaError::StaleElement(_)) if !stale => stale = true,
                tree => return tree,
            }
        }
    }

    async fn click(
        &self,
        req: &ClickRequest,
        target: Option<&ElementIdentity>,
        bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        if let Some(target) = target {
            if !matches!(req.button, MouseButton::Left) || req.click_count != 1 {
                return Err(CuaError::Unsupported(
                    "AT-SPI2 supports single primary clicks only".into(),
                ));
            }
            let mut outcome = self
                .element(&req.app, req.window_id.as_deref(), target)
                .await?
                .invoke(None)
                .await?;
            if outcome.delivered {
                let app = req.app.clone();
                if let Ok(Some(note)) = self.x11(move |x| Ok(x.input_feedback("", &app).note)).await {
                    outcome.note = Some(note);
                }
            }
            return Ok(outcome);
        }
        let button = match req.button {
            MouseButton::Left => 1,
            MouseButton::Middle => 2,
            MouseButton::Right => 3,
        };
        let point = req
            .x
            .zip(req.y)
            .ok_or_else(|| CuaError::InvalidArgument("x and y required".into()))?;
        self.pointer(
            &req.app,
            req.window_id.as_deref(),
            bounds,
            PointerAction::Buttons(Some(point), button, req.click_count),
        )
        .await
    }

    async fn perform_secondary_action(
        &self,
        req: &SecondaryActionRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        self.element(&req.app, req.window_id.as_deref(), target)
            .await?
            .invoke(Some(&req.action))
            .await
    }

    async fn scroll(
        &self,
        req: &ScrollRequest,
        target: Option<&ElementIdentity>,
        bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        let point = if let Some(target) = target {
            self.element(&req.app, req.window_id.as_deref(), target)
                .await?;
            if !target.bounds.is_valid() {
                return Err(CuaError::StaleElement("missing element bounds".into()));
            }
            Some(target.bounds.center())
        } else {
            match (req.x, req.y) {
                (None, None) => None,
                (Some(x), Some(y)) => Some((x, y)),
                _ => return Err(CuaError::InvalidArgument("provide both x and y".into())),
            }
        };
        let button = match req.direction {
            ScrollDirection::Up => 4,
            ScrollDirection::Down => 5,
            ScrollDirection::Left => 6,
            ScrollDirection::Right => 7,
        };
        self.pointer(
            &req.app,
            req.window_id.as_deref(),
            bounds,
            PointerAction::Buttons(point, button, (req.pages * 3.).round().max(1.) as u32),
        )
        .await
    }

    async fn drag(&self, req: &DragRequest, bounds: Rect) -> CuaResult<ActionOutcome> {
        self.pointer(
            &req.app,
            req.window_id.as_deref(),
            Some(bounds),
            PointerAction::Drag((req.from_x, req.from_y), (req.to_x, req.to_y)),
        )
        .await
    }

    async fn type_text(&self, req: &TypeTextRequest) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let typed = req.text.chars().count();
        self.x11(move |x| x.type_text(&req.app, req.window_id.as_deref(), &req.text))
            .await?;
        Ok(delivered(&format!(
            "typed {typed} characters into the focused control of the window"
        )))
    }

    async fn press_key(&self, req: &PressKeyRequest) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let summary = format!("pressed {}", req.key);
        self.x11(move |x| {
            x.press_key(&req.app, req.window_id.as_deref(), &req.key)?;
            Ok(x.input_feedback(&summary, &req.app))
        })
        .await
    }

    async fn set_value(
        &self,
        req: &SetValueRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        self.element(&req.app, req.window_id.as_deref(), target)
            .await?
            .set_value(&req.value)
            .await
    }

    async fn insert_text(
        &self,
        req: &SetValueRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        if req.value.is_empty() || req.value.len() > 65536 || req.value.contains('\0') {
            return Err(CuaError::InvalidArgument(
                "insert requires 1–65536 UTF-8 bytes without NUL".into(),
            ));
        }
        let (win, addr) = self.resolve(&req.app, req.window_id.as_deref()).await?;
        let field = ax::verify(&win, addr.as_deref(), target).await?;
        let bounds = target.bounds;
        let value = req.value.clone();
        let (_cancel, mut cancelled) = tokio::sync::oneshot::channel::<()>();
        self.x11(move |x| {
            tokio::runtime::Handle::current().block_on(async {
                let insert = async {
                    let check_window = || {
                        x.recheck(&win)?;
                        let point = bounds.drop_point(win.summary.bounds.width, win.summary.bounds.height);
                        let Some(point) = point.filter(|_| x.foreground(&win).unwrap_or(false)) else {
                            return Err(CuaError::SafetyDenied("insert requires a focused window and visible entry".into()));
                        };
                        x.visible_point(&win, point)?;
                        Ok(())
                    };
                    check_window()?;
                    if field.insert_if_supported(&value, check_window).await? {
                        if !x.foreground(&win).unwrap_or(false) {
                            return Err(CuaError::UncertainDelivery("focus changed during insertion".into()));
                        }
                        return Ok(());
                    }
                    x.drop_text(&win, &field, bounds, &value).await
                };
                tokio::select! {
                    biased;
                    _ = &mut cancelled => Err(CuaError::UncertainDelivery("insert cancelled; inspect the entry".into())),
                    result = tokio::time::timeout(Duration::from_secs(4), insert) =>
                        result.map_err(|_| CuaError::UncertainDelivery("insert timed out; inspect the entry".into()))?,
                }
            })
        }).await?;
        Ok(delivered("inserted once and verified the AT-SPI2 entry"))
    }

    async fn paste_text(
        &self,
        req: &SetValueRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        if req.value.is_empty() || req.value.len() > 65536 || req.value.contains('\0') {
            return Err(CuaError::InvalidArgument(
                "paste requires 1–65536 UTF-8 bytes without NUL".into(),
            ));
        }
        let (win, addr) = self.resolve(&req.app, req.window_id.as_deref()).await?;
        let field = ax::verify(&win, addr.as_deref(), target).await?;
        let value = req.value.clone();
        // Dropping the caller cancels the transaction even in a blocking X11 task.
        let (_cancel, mut cancelled) = tokio::sync::oneshot::channel::<()>();
        self.x11(move |x| {
            tokio::runtime::Handle::current().block_on(async {
                tokio::select! {
                    biased;
                    _ = &mut cancelled => Err(CuaError::UncertainDelivery("paste cancelled; inspect the entry".into())),
                    result = tokio::time::timeout(Duration::from_secs(4), x.paste(&win, &field, &value)) =>
                        result.map_err(|_| CuaError::UncertainDelivery("paste timed out; inspect the entry".into()))?,
                }
            })
        }).await?;
        Ok(delivered("pasted once and verified the AT-SPI2 entry"))
    }

    async fn read_element_value(
        &self,
        app: &str,
        id: Option<&str>,
        target: &ElementIdentity,
    ) -> CuaResult<Option<String>> {
        if target.is_password {
            return Ok(None);
        }
        self.element(app, id, target).await?.read().await.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromium_classes_are_exact() {
        for name in [
            "Google-chrome",
            "Google Chrome",
            "Chromium",
            "Brave-browser",
            "Microsoft-edge",
        ] {
            assert!(chromium_window(name));
        }
        for name in ["Firefox", "Chrome Notes", "Chromium editor", "Electron"] {
            assert!(!chromium_window(name));
        }
    }

    #[tokio::test]
    #[ignore = "isolated Xvfb and AT-SPI with two Chrome fixtures (plain and forced AX)"]
    async fn chrome_renderer_accessibility() {
        let display = std::env::var("CUA_PRIVATE_XVFB").unwrap();
        assert_eq!(display, std::env::var("DISPLAY").unwrap());
        assert!(display.strip_prefix(':').unwrap().parse::<u32>().unwrap() >= 99);
        let backend = LinuxBackend::for_display(&display).unwrap();
        let session = crate::CuaSession::new(std::sync::Arc::new(backend));
        for key in ["CUA_CHROME_PLAIN", "CUA_CHROME_AX"] {
            let app = std::env::var(key).unwrap();
            let windows = session.list_windows(&app).await.unwrap();
            let win = windows
                .iter()
                .find(|w| w.title.contains("AXFixture12"))
                .unwrap();
            let args = json!({"app":app,"window_id":win.window_id,"include_screenshot":false});
            let state = session
                .dispatch_tool_local("get_app_state", &args)
                .await
                .unwrap();
            assert!(state.screenshot.is_none());
            let value = state.value;
            eprintln!(
                "{key} {}: {} ({})",
                value["app"], value["ax_status"], value["element_count"]
            );
            if key == "CUA_CHROME_PLAIN" {
                assert_eq!(value["ax_status"], "no_controls", "{}", value["notes"]);
                assert!(value["notes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n == crate::contract::CHROMIUM_AX_HINT));
            } else {
                let tree = value["rendered_tree"].as_str().unwrap();
                assert!(tree.contains("DistantFixtureButton"));
                assert!(tree.contains("password text"));
                assert!(!value.to_string().contains("HiddenFixtureValue"));
                assert!(!value.to_string().contains("--force-renderer-accessibility"));
            }
        }
    }

    #[test]
    fn local_displays_only() {
        for bad in [
            "",
            ":",
            ":.1",
            ":77.",
            ":+7",
            ":7.0.0",
            " :77",
            ":77\n",
            ":65536",
            "host:77",
            "localhost:77",
            "unix/:77",
        ] {
            assert!(LinuxBackend::for_display(bad).is_err(), "{bad}");
        }
        for good in [":77", ":77.1"] {
            assert_eq!(
                LinuxBackend::for_display(good).unwrap().display(),
                Some(good)
            );
        }
    }

    #[tokio::test]
    async fn unset_display_is_not_ready() {
        let backend = LinuxBackend {
            display: None,
            ..LinuxBackend::new()
        };
        assert_eq!(backend.diagnostics().await.unwrap()["ready"], false);
        assert!(backend.list_apps().await.is_err());
    }
}
