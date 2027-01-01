mod capture;
mod fit;
#[cfg(test)]
mod menus;
mod paste;
mod xdnd;

use crate::contract::{
    is_denied_password_manager, parse_key_chord, CuaError, CuaResult, KeyChord, Rect, WindowSummary,
};
pub(super) use capture::CaptureCache;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, FocusInEvent, GetPropertyReply,
    GrabMode, GrabStatus, KeyButMask, KeyPressEvent, MapState, NotifyDetail, NotifyMode, Window,
    FOCUS_IN_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use zeroize::Zeroizing;

/// How long the window manager may take to focus and raise a window.
const ACTIVATE_TIMEOUT: Duration = Duration::from_millis(1500);

pub(super) struct X11 {
    conn: RustConnection,
    root: Window,
    pub(super) display: String,
}

#[derive(Debug, Clone)]
pub(super) struct X11WindowInfo {
    window: Window,
    pub menu: bool,
    instance: String,
    pub summary: WindowSummary,
    pub frame: Rect,
    /// Another window of this process has the same title and position.
    pub ambiguous_geometry: bool,
    /// Another window of this process has the same position, whatever its title.
    pub shared_position: bool,
}

/// Chrome and Chromium, whose windows take keys sent to them by other programs.
fn is_chromium(instance: &str) -> bool {
    let instance = instance.to_ascii_lowercase();
    // A window of a named profile adds its folder in parentheses.
    let name = instance.split(" (").next().unwrap_or_default();
    [
        "google-chrome",
        "google-chrome-beta",
        "google-chrome-unstable",
        "chromium",
        "chromium-browser",
    ]
    .contains(&name)
}

fn takes_keys(win: &X11WindowInfo) -> bool {
    !win.menu && !win.summary.minimized && is_chromium(&win.instance)
}

fn wm_class(raw: &str) -> (&str, &str) {
    let mut fields = raw.split('\0');
    let instance = fields.next().unwrap_or_default();
    let class = fields.next().filter(|s| !s.is_empty()).unwrap_or(instance);
    (instance, class)
}

impl X11WindowInfo {
    pub fn matches(&self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() {
            return false;
        }
        if q.bytes().all(|c| c.is_ascii_digit()) {
            return q.parse::<u32>().ok() == Some(self.summary.pid);
        }
        let normalize = |s: &str| s.to_ascii_lowercase().replace(['-', '_'], " ");
        normalize(&self.summary.app_name) == normalize(q)
            || self.instance.eq_ignore_ascii_case(q)
            || (!self.menu && self.summary.title.eq_ignore_ascii_case(q))
    }
}

fn select(windows: Vec<X11WindowInfo>, app: &str, id: Option<&str>) -> CuaResult<X11WindowInfo> {
    let mut matches = windows
        .into_iter()
        .filter(|w| w.matches(app) && id.is_none_or(|id| id == w.summary.window_id));
    let first = matches.next().ok_or_else(|| {
        CuaError::NotFound(format!(
            "no matching X11 window for '{app}' and windowId {id:?}; refresh listWindows"
        ))
    })?;
    if matches.next().is_some() {
        return Err(CuaError::InvalidArgument(format!(
            "multiple X11 windows for '{app}'; use listWindows and specify windowId"
        )));
    }
    Ok(first)
}

fn grab_message(what: &str, menu: Option<String>) -> String {
    let Some(menu) = menu else { return what.into() };
    let menu: String = menu.chars().filter(|c| !c.is_control()).take(64).collect();
    format!("{what}. A menu of \"{menu}\" is open and may hold the pointer and keyboard. If it is not yours to close, ask the user to close it, then retry")
}

fn uncertain(e: impl std::fmt::Display) -> CuaError {
    CuaError::UncertainDelivery(format!("X11 input not confirmed; do not replay: {e}"))
}

fn xerr(e: impl std::fmt::Display) -> CuaError {
    CuaError::Platform(format!("X11: {e}"))
}

fn bus_property(reply: GetPropertyReply) -> Option<String> {
    if reply.type_ != u32::from(AtomEnum::STRING) || reply.format != 8 || reply.bytes_after != 0 {
        return None;
    }
    let mut addr = String::from_utf8(reply.value).ok()?;
    if addr.ends_with('\0') {
        addr.pop();
    }
    (!addr.is_empty() && !addr.chars().any(char::is_control)).then_some(addr)
}

fn client_ids(
    root: Window,
    client_list: u32,
    list: &GetPropertyReply,
    property: impl Fn(Window, &[u8], AtomEnum) -> CuaResult<GetPropertyReply>,
) -> CuaResult<impl Iterator<Item = Window> + '_> {
    let ids = list.value32().into_iter().flatten();
    if list.type_ == u32::from(AtomEnum::WINDOW) && list.format == 32 {
        return Ok(ids);
    }
    if list.type_ != x11rb::NONE || list.format != 0 {
        return Err(xerr("invalid EWMH _NET_CLIENT_LIST; expected WINDOW/32"));
    }

    // xfwm4 deletes the list when its last client closes. Verify the WM is still live.
    let check = |window| -> CuaResult<Option<Window>> {
        let reply = property(window, b"_NET_SUPPORTING_WM_CHECK", AtomEnum::WINDOW)?;
        if reply.type_ != u32::from(AtomEnum::WINDOW) || reply.value_len != 1 {
            return Ok(None);
        }
        Ok(reply.value32().and_then(|mut ids| ids.next()))
    };
    let missing = || xerr("missing EWMH _NET_CLIENT_LIST");
    let wm = check(root)?
        .filter(|&id| id != 0 && id != root)
        .ok_or_else(missing)?;
    if check(wm)? != Some(wm) {
        return Err(missing());
    }
    let supported = property(root, b"_NET_SUPPORTED", AtomEnum::ATOM)?;
    if supported.type_ != u32::from(AtomEnum::ATOM)
        || !supported
            .value32()
            .is_some_and(|mut atoms| atoms.any(|a| a == client_list))
    {
        return Err(missing());
    }
    Ok(ids)
}

impl X11 {
    pub fn connect(display: String) -> CuaResult<Self> {
        // A bare :N makes x11rb try localhost TCP after the Unix socket.
        let (conn, screen) = RustConnection::connect(Some(&format!("unix/{display}")))
            .map_err(|e| CuaError::Platform(format!("X11 connect failed for {display}: {e}")))?;
        let root = conn.setup().roots[screen].root;
        Ok(Self {
            conn,
            root,
            display,
        })
    }

    fn atom(&self, name: &[u8]) -> CuaResult<u32> {
        Ok(self
            .conn
            .intern_atom(false, name)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?
            .atom)
    }

    fn property(&self, window: Window, atom: u32, kind: AtomEnum) -> CuaResult<GetPropertyReply> {
        let reply = self
            .conn
            .get_property(false, window, atom, kind, 0, 16384)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        if reply.bytes_after != 0 {
            return Err(xerr("truncated window property"));
        }
        Ok(reply)
    }

    fn string(&self, win: Window, atom: u32) -> CuaResult<String> {
        Ok(
            String::from_utf8_lossy(&self.property(win, atom, AtomEnum::ANY)?.value)
                .trim_end_matches('\0')
                .to_owned(),
        )
    }

    /// Use this connection's screen, not the host process's DISPLAY.
    pub fn atspi_address(&self) -> Option<String> {
        let atom = self
            .conn
            .intern_atom(true, b"AT_SPI_BUS")
            .ok()?
            .reply()
            .ok()?
            .atom;
        if atom == 0 {
            return None;
        }
        let reply = self
            .conn
            .get_property(false, self.root, atom, AtomEnum::STRING, 0, 1024)
            .ok()?
            .reply()
            .ok()?;
        bus_property(reply)
    }

    fn active(&self) -> CuaResult<Option<Window>> {
        let active = self.property(
            self.root,
            self.atom(b"_NET_ACTIVE_WINDOW")?,
            AtomEnum::WINDOW,
        )?;
        Ok(active.value32().and_then(|mut v| v.next()))
    }

    fn info(&self, win: Window, focused: bool) -> CuaResult<Option<X11WindowInfo>> {
        self.window_info(win, focused, None)
    }

    fn window_info(
        &self,
        win: Window,
        focused: bool,
        menu_pid: Option<u32>,
    ) -> CuaResult<Option<X11WindowInfo>> {
        let pid = self
            .property(win, self.atom(b"_NET_WM_PID")?, AtomEnum::CARDINAL)?
            .value32()
            .and_then(|mut v| v.next())
            .unwrap_or_default();
        let pid = menu_pid.unwrap_or(pid);
        if pid == 0 {
            return Ok(None);
        }
        let mut title = self.string(win, self.atom(b"_NET_WM_NAME")?)?;
        if title.is_empty() {
            title = self.string(win, AtomEnum::WM_NAME.into())?;
        }
        let raw = self.string(win, AtomEnum::WM_CLASS.into())?;
        let (instance, class) = wm_class(&raw);
        if [instance, class, &title]
            .into_iter()
            .any(is_denied_password_manager)
        {
            return Ok(None);
        }
        let geom = self
            .conn
            .get_geometry(win)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        let trans = self
            .conn
            .translate_coordinates(win, self.root, 0, 0)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        if geom.root != self.root || !trans.same_screen {
            return Ok(None);
        }
        let bounds = Rect {
            x: trans.dst_x.into(),
            y: trans.dst_y.into(),
            width: geom.width.into(),
            height: geom.height.into(),
        };
        let ext = self.property(win, self.atom(b"_NET_FRAME_EXTENTS")?, AtomEnum::CARDINAL)?;
        let edges = ext
            .value32()
            .into_iter()
            .flatten()
            .map(|v| v as i32)
            .collect::<Vec<_>>();
        let frame = match edges.as_slice() {
            &[left, right, top, bottom] if edges.iter().all(|e| (0..=65535).contains(e)) => Rect {
                x: bounds.x - left,
                y: bounds.y - top,
                width: bounds.width + left + right,
                height: bounds.height + top + bottom,
            },
            _ => bounds,
        };
        let attrs = self
            .conn
            .get_window_attributes(win)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        Ok(Some(X11WindowInfo {
            window: win,
            menu: menu_pid.is_some(),
            instance: instance.into(),
            frame,
            ambiguous_geometry: false,
            shared_position: false,
            summary: WindowSummary {
                window_id: format!("{}/{pid}/0x{win:x}", self.display),
                pid,
                bounds,
                focused,
                layer: None,
                minimized: attrs.map_state != MapState::VIEWABLE,
                app_name: if class.is_empty() {
                    title.clone()
                } else {
                    class.into()
                },
                title,
            },
        }))
    }

    pub fn list_x11_windows(&self) -> CuaResult<Vec<X11WindowInfo>> {
        let client_list = self.atom(b"_NET_CLIENT_LIST")?;
        let list = self.property(self.root, client_list, AtomEnum::WINDOW)?;
        let ids = client_ids(self.root, client_list, &list, |win, name, kind| {
            self.property(win, self.atom(name)?, kind)
        })?;
        let active = self.active()?;
        let mut windows = Vec::new();
        let menus = self.menu_windows()?;
        for win in ids {
            if menus.contains(&win) {
                continue;
            }
            if let Some(info) = self.info(win, Some(win) == active)? {
                windows.push(info);
            }
        }
        for win in menus {
            // Popups often disappear while the list is being assembled.
            if let Ok(Some(menu)) = self.menu_info(win) {
                windows.push(menu);
            }
        }
        for i in 0..windows.len() {
            let w = &windows[i];
            let mut same_position = windows.iter().filter(|other| {
                w.window != other.window
                    && w.summary.pid == other.summary.pid
                    && [w.frame, w.summary.bounds]
                        .iter()
                        .any(|r| *r == other.frame || *r == other.summary.bounds)
            });
            let shared = same_position.clone().next().is_some();
            let ambiguous = same_position.any(|other| w.summary.title == other.summary.title);
            windows[i].shared_position = shared;
            windows[i].ambiguous_geometry = ambiguous;
        }
        Ok(windows)
    }

    pub fn resolve_x11_window(&self, app: &str, id: Option<&str>) -> CuaResult<X11WindowInfo> {
        select(self.list_x11_windows()?, app, id)
    }

    pub fn recheck(&self, expected: &X11WindowInfo) -> CuaResult<()> {
        self.rechecked_window(expected).map(|_| ())
    }

    fn rechecked_window(&self, expected: &X11WindowInfo) -> CuaResult<X11WindowInfo> {
        let live = self.resolve_x11_window(
            &expected.summary.pid.to_string(),
            Some(&expected.summary.window_id),
        )?;
        if live.summary.bounds != expected.summary.bounds
            || live.menu != expected.menu
            || live.summary.app_name != expected.summary.app_name
            || live.summary.title != expected.summary.title
            || live.frame != expected.frame
            || live.ambiguous_geometry != expected.ambiguous_geometry
        {
            return Err(CuaError::StaleElement(
                "X11 window changed; observe again".into(),
            ));
        }
        Ok(live)
    }
}

type Point = (i32, i32);
pub(super) enum PointerAction {
    Buttons(Option<Point>, u8, u32),
    Drag(Point, Point),
}

fn absolute(bounds: Rect, (x, y): Point) -> CuaResult<(i16, i16)> {
    let invalid =
        || CuaError::InvalidArgument("point outside X11 client or coordinate range".into());
    if !(0..bounds.width).contains(&x) || !(0..bounds.height).contains(&y) {
        return Err(invalid());
    }
    Ok((
        i16::try_from(bounds.x + x).map_err(|_| invalid())?,
        i16::try_from(bounds.y + y).map_err(|_| invalid())?,
    ))
}

impl X11 {
    fn same_client(&self, a: Window, b: Window) -> bool {
        (a ^ b) & !self.conn.setup().resource_id_mask == 0
    }

    fn owns_focus(&self, window: Window) -> CuaResult<bool> {
        // GTK uses a private focus child. Require both ancestry and the same
        // X client; never treat an unrelated transient or WM frame as focus.
        let mut focus = self
            .conn
            .get_input_focus()
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?
            .focus;
        for _ in 0..32 {
            if focus == window {
                return Ok(true);
            }
            if focus <= 1 || focus == self.root || !self.same_client(window, focus) {
                break;
            }
            focus = self
                .conn
                .query_tree(focus)
                .map_err(xerr)?
                .reply()
                .map_err(xerr)?
                .parent;
        }
        Ok(false)
    }

    pub(super) fn visible_point(&self, win: &X11WindowInfo, p: Point) -> CuaResult<(i16, i16)> {
        let (x, y) = self.screen_point(win, p)?;
        // Walk the actual topmost child chain, including WM frames and override-redirect popups.
        let mut parent = self.root;
        let mut inside = false;
        for _ in 0..32 {
            let reply = self
                .conn
                .translate_coordinates(self.root, parent, x, y)
                .map_err(xerr)?
                .reply()
                .map_err(xerr)?;
            if !reply.same_screen {
                break;
            }
            if inside && reply.child == 0 {
                return Ok((x, y));
            }
            if reply.child == 0 || (inside && !self.same_client(win.window, reply.child)) {
                break;
            }
            inside |= reply.child == win.window;
            parent = reply.child;
        }
        Err(CuaError::SafetyDenied(
            "X11 target point is covered".into(),
        ))
    }

    /// Ask the window manager to show, raise and focus the window, as a taskbar
    /// click does. Nothing is sent to the application itself.
    pub fn activate(&self, win: &X11WindowInfo) -> CuaResult<()> {
        if win.menu {
            return Err(CuaError::SafetyDenied(
                "Cannot activate an X11 menu as a normal window".into(),
            ));
        }
        let ready = || -> CuaResult<bool> {
            Ok(self.active()? == Some(win.window) && self.owns_focus(win.window)?)
        };
        if !win.summary.minimized && ready()? {
            return Ok(());
        }
        // Source 2 is direct user action, which focus stealing prevention lets through.
        let message = ClientMessageEvent::new(
            32,
            win.window,
            self.atom(b"_NET_ACTIVE_WINDOW")?,
            [2u32, 0, 0, 0, 0],
        );
        self.conn
            .send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                message,
            )
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        let deadline = Instant::now() + ACTIVATE_TIMEOUT;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(30));
            if ready()? {
                // Focus can arrive just before the window is raised.
                std::thread::sleep(Duration::from_millis(80));
                return Ok(());
            }
        }
        Err(CuaError::SafetyDenied(
            "the window manager did not focus the selected X11 window; a dialog of the same \
             application may be open (see listWindows)"
                .into(),
        ))
    }

    /// Read-only: do not activate a window merely to observe its tree.
    pub fn foreground(&self, win: &X11WindowInfo) -> CuaResult<bool> {
        if self.client_pid(win)? != win.summary.pid {
            return Err(CuaError::SafetyDenied("X11 window owner mismatch".into()));
        }
        Ok(!win.summary.minimized
            && self.active()? == Some(win.window)
            && self.owns_focus(win.window)?)
    }

    /// Hold the server so that nothing can move focus between this check and the input.
    fn grab_focused(&self, win: &X11WindowInfo) -> CuaResult<()> {
        self.conn
            .grab_server()
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        // An autocomplete popup can be visible without grabbing input.
        // Ordinary targets still have to pass the device grab probe.
        if win.menu {
            return Err(CuaError::SafetyDenied(grab_message(
                "X11 menu open; ordinary input refused",
                self.open_menu(),
            )));
        }
        let live = self
            .info(win.window, self.active()? == Some(win.window))?
            .ok_or_else(|| xerr("window vanished"))?;
        if live.summary != win.summary {
            return Err(CuaError::StaleElement(
                "X11 window changed; observe again".into(),
            ));
        }
        if live.summary.minimized || !live.summary.focused || !self.owns_focus(win.window)? {
            return Err(CuaError::SafetyDenied(
                "XTEST requires the selected X11 window to be focused".into(),
            ));
        }
        Ok(())
    }

    fn fake_input(&self, kind: u8, detail: u8, x: i16, y: i16) -> CuaResult<()> {
        self.conn
            .xtest_fake_input(kind, detail, 0, self.root, x, y, 0)
            .map_err(xerr)?
            .check()
            .map_err(xerr)
    }

    pub fn pointer(
        &self,
        app: &str,
        id: Option<&str>,
        bounds: Option<Rect>,
        action: PointerAction,
    ) -> CuaResult<()> {
        let found = self.resolve_x11_window(app, id)?;
        let win = if found.menu {
            if !matches!(
                action,
                PointerAction::Buttons(_, 1..=3, 1) | PointerAction::Buttons(_, 4..=7, _)
            ) {
                return Err(CuaError::SafetyDenied(
                    "Use a single click or scroll on a menu".into(),
                ));
            }
            self.grab_menu(&found)?;
            found
        } else {
            // Don't raise an unrelated background window for an impossible point.
            // visible_point checks again under the server grab after activation.
            if !found.summary.focused {
                let b = found.summary.bounds;
                match action {
                    PointerAction::Buttons(p, _, _) => {
                        self.screen_point(&found, p.unwrap_or((b.width / 2, b.height / 2)))?;
                    }
                    PointerAction::Drag(start, end) => {
                        self.screen_point(&found, start)?;
                        self.screen_point(&found, end)?;
                    }
                }
            }
            self.activate(&found)?;
            let live = self.resolve_x11_window(app, Some(&found.summary.window_id))?;
            self.grab_focused(&live)?;
            live
        };
        let conn = &self.conn;
        // Keep the final checks and input together. No async work under this short server grab;
        // dropping this dedicated connection releases the grab on every error path.
        let s = &win.summary;
        if bounds.is_some_and(|r| r != s.bounds) {
            return Err(CuaError::StaleElement(
                "X11 window changed; observe again".into(),
            ));
        }
        let (start, end, button, count) = match action {
            PointerAction::Buttons(p, button, n) if (1..=64).contains(&n) => (
                p.unwrap_or((s.bounds.width / 2, s.bounds.height / 2)),
                None,
                button,
                n,
            ),
            PointerAction::Drag(start, end) => (start, Some(self.visible_point(&win, end)?), 1, 1),
            _ => {
                return Err(CuaError::InvalidArgument(
                    "expected 1..64 pointer events".into(),
                ))
            }
        };
        let (x, y) = self.visible_point(&win, start)?;
        let status = conn
            .grab_pointer(
                false,
                win.window,
                EventMask::NO_EVENT,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                0u32,
                0u32,
                0u32,
            )
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?
            .status;
        if status == GrabStatus::SUCCESS {
            conn.ungrab_pointer(0u32)
                .map_err(xerr)?
                .check()
                .map_err(xerr)?;
        } else if !win.menu || status != GrabStatus::ALREADY_GRABBED {
            return Err(CuaError::SafetyDenied(grab_message(
                "X11 pointer is grabbed; nothing was clicked",
                self.open_menu(),
            )));
        }
        let send = |kind, detail, x, y| self.fake_input(kind, detail, x, y);
        send(6, 0, x, y)?;
        let pointer = conn
            .query_pointer(win.window)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        if !pointer.same_screen
            || (pointer.root_x, pointer.root_y) != (x, y)
            || u16::from(pointer.mask) != 0
        {
            return Err(CuaError::SafetyDenied(
                "X11 pointer moved or modifiers/buttons held".into(),
            ));
        }
        for _ in 0..count {
            send(4, button, x, y).map_err(uncertain)?;
            let motion = end.map(|(ex, ey)| send(6, 0, ex, ey)).transpose();
            let release = send(5, button, x, y);
            motion.and(release).map_err(uncertain)?;
        }
        self.release_after_input()
    }

    fn open_menu(&self) -> Option<String> {
        let window = *self.menu_windows().ok()?.first()?;
        let raw = self.string(window, AtomEnum::WM_CLASS.into()).ok()?;
        Some(wm_class(&raw).1.to_owned())
    }

    // Delivery already happened. A disappearing menu is normal, never a
    // reason to retry the action or report a stale input target.
    pub(super) fn input_feedback(
        &self,
        summary: &str,
        app: &str,
    ) -> crate::contract::ActionOutcome {
        let mut outcome = super::delivered(summary);
        std::thread::sleep(Duration::from_millis(80));
        if let Some(menu) = self
            .menu_windows()
            .ok()
            .and_then(|wins| wins.first().copied())
            .and_then(|win| self.menu_info(win).ok().flatten())
            .filter(|m| m.matches(app))
        {
            outcome.note = Some(format!(
                "X11 menu open: window_id {}. Use getScreenshot on this menu.",
                menu.summary.window_id
            ));
        }
        outcome
    }

    /// Root children, top first. Override-redirect menus bypass the WM.
    fn menu_windows(&self) -> CuaResult<Vec<Window>> {
        let kind = self.atom(b"_NET_WM_WINDOW_TYPE")?;
        let menus = [
            self.atom(b"_NET_WM_WINDOW_TYPE_MENU")?,
            self.atom(b"_NET_WM_WINDOW_TYPE_POPUP_MENU")?,
            self.atom(b"_NET_WM_WINDOW_TYPE_DROPDOWN_MENU")?,
            self.atom(b"_NET_WM_WINDOW_TYPE_COMBO")?,
        ];
        let children = self
            .conn
            .query_tree(self.root)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?
            .children;
        let mut result = Vec::new();
        for window in children.into_iter().rev() {
            let Ok(attrs) = self
                .conn
                .get_window_attributes(window)
                .map_err(xerr)?
                .reply()
            else {
                continue;
            };
            if !attrs.override_redirect || attrs.map_state != MapState::VIEWABLE {
                continue;
            }
            let types = self.property(window, kind, AtomEnum::ATOM)?;
            if types
                .value32()
                .is_some_and(|mut values| values.any(|t| menus.contains(&t)))
            {
                result.push(window);
            }
        }
        Ok(result)
    }

    fn menu_info(&self, window: Window) -> CuaResult<Option<X11WindowInfo>> {
        let pid = self.resource_pid(window)?;
        let Some(mut info) = self.window_info(window, false, Some(pid))? else {
            return Ok(None);
        };
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).map_err(xerr)?;
        if info.summary.minimized || is_denied_password_manager(&exe.to_string_lossy()) {
            return Ok(None);
        }
        if info.instance.is_empty() {
            info.summary.app_name = exe
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
        }
        info.summary.title = format!("[Menu] {}", info.summary.app_name);
        Ok(Some(info))
    }

    /// X does not identify the grab owner. This narrow exception for the
    /// topmost menu is not proof its client holds the grab. Keep the server
    /// locked through hit testing and delivery; errors drop the connection.
    fn grab_menu(&self, win: &X11WindowInfo) -> CuaResult<()> {
        self.conn
            .grab_server()
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        if !win.menu
            || self.menu_windows()?.first() != Some(&win.window)
            || !self
                .menu_info(win.window)?
                .is_some_and(|live| live.summary == win.summary && live.instance == win.instance)
        {
            return Err(CuaError::SafetyDenied(grab_message(
                "Not the topmost visible X11 menu",
                self.open_menu(),
            )));
        }
        Ok(())
    }

    fn release_after_input(&self) -> CuaResult<()> {
        self.conn
            .ungrab_server()
            .map_err(uncertain)?
            .check()
            .map_err(uncertain)
    }

    /// The process that owns the window's connection, as the X server sees it.
    /// `_NET_WM_PID` is only what the application says about itself.
    pub fn client_pid(&self, win: &X11WindowInfo) -> CuaResult<u32> {
        self.resource_pid(win.window)
    }

    fn resource_pid(&self, window: Window) -> CuaResult<u32> {
        self.conn.res_query_version(1, 2).map_err(xerr)?;
        let reply = self
            .conn
            .res_query_client_ids(&[ClientIdSpec {
                client: window,
                mask: ClientIdMask::LOCAL_CLIENT_PID.into(),
            }])
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        reply
            .ids
            .iter()
            .find(|id| u32::from(id.spec.mask) == u32::from(ClientIdMask::LOCAL_CLIENT_PID))
            .and_then(|id| id.value.first().copied())
            .ok_or_else(|| xerr("the server does not know the window's process"))
    }

    /// Type once into whatever holds the keyboard focus of exactly this window.
    pub fn type_secret(&self, win: &X11WindowInfo, text: &str) -> CuaResult<()> {
        let map = self.keymap()?;
        let shift = map.modifier(SHIFT)?;
        let keys = text
            .chars()
            .map(|c| map.stroke(char_keysym(c)?))
            .collect::<Option<Vec<_>>>()
            .map(Zeroizing::new)
            .ok_or_else(|| {
                CuaError::Unsupported(
                    "the value has a character the current keyboard layout cannot type; nothing was typed"
                        .into(),
                )
            })?;
        self.guarded_keys(win, false, || {
            for &(code, shifted) in keys.iter() {
                let modifiers: &[u8] = if shifted { &[shift] } else { &[] };
                self.tap(code, modifiers)?;
            }
            Ok(())
        })
    }

    /// Never activate or retarget a window after typing a secret.
    pub fn submit_secret(&self, win: &X11WindowInfo) -> CuaResult<()> {
        let Some((code, false)) = self.keymap()?.stroke(0xff0d) else {
            return Err(CuaError::Unsupported("no unmodified Return key".into()));
        };
        self.guarded_keys(win, false, || self.tap(code, &[]))
    }

    fn keymap(&self) -> CuaResult<Keymap> {
        let setup = self.conn.setup();
        let min = setup.min_keycode;
        let map = self
            .conn
            .get_keyboard_mapping(min, setup.max_keycode - min + 1)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        let modifiers = self
            .conn
            .get_modifier_mapping()
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        let modifier = |row: usize| {
            let width = usize::from(modifiers.keycodes_per_modifier());
            modifiers
                .keycodes
                .iter()
                .skip(row * width)
                .take(width)
                .copied()
                .find(|&code| code != 0)
        };
        Ok(Keymap {
            min,
            per_code: map.keysyms_per_keycode.into(),
            // The rows are Shift, Lock, Control, Mod1 (Alt) and so on.
            modifiers: [modifier(0), modifier(2), modifier(3)],
            keysyms: map.keysyms,
        })
    }

    /// Run `send` while the window has the focus, nobody else holds the
    /// keyboard and no held modifier would change the keys.
    fn guarded_keys(
        &self,
        win: &X11WindowInfo,
        menu_navigation: bool,
        send: impl FnOnce() -> CuaResult<()>,
    ) -> CuaResult<()> {
        let conn = &self.conn;
        if menu_navigation {
            self.grab_menu(win)?;
            self.visible_point(
                win,
                (win.summary.bounds.width / 2, win.summary.bounds.height / 2),
            )?;
        } else {
            self.grab_focused(win)?;
        }
        let held = u16::from(
            conn.query_pointer(win.window)
                .map_err(xerr)?
                .reply()
                .map_err(xerr)?
                .mask,
        );
        // Caps Lock, a held modifier or a second layout would change the characters.
        if let Some(reason) = held_reason(held) {
            return Err(CuaError::SafetyDenied(format!("{reason}; nothing was typed")));
        }
        let status = conn
            .grab_keyboard(false, win.window, 0u32, GrabMode::ASYNC, GrabMode::ASYNC)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?
            .status;
        if status == GrabStatus::SUCCESS {
            conn.ungrab_keyboard(0u32)
                .map_err(xerr)?
                .check()
                .map_err(xerr)?;
            if menu_navigation && !self.owns_focus(win.window)? {
                return Err(CuaError::SafetyDenied(
                    "Menu has neither keyboard grab nor focus".into(),
                ));
            }
        } else if !menu_navigation || status != GrabStatus::ALREADY_GRABBED {
            return Err(CuaError::SafetyDenied(grab_message(
                "another program holds the keyboard; nothing was typed",
                self.open_menu(),
            )));
        }
        send()?;
        self.release_after_input()
    }

    /// Someone at the same desktop may hold a key or a button for a moment. Wait
    /// for its release; `guarded_keys` still refuses when it stays down.
    fn wait_for_release(&self) -> CuaResult<()> {
        let start = std::time::Instant::now();
        loop {
            let pointer = self.conn.query_pointer(self.root).map_err(xerr)?;
            let held = u16::from(pointer.reply().map_err(xerr)?.mask);
            if held & HELD == 0 || start.elapsed() > RELEASE_WAIT {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether keys go straight to this window instead of to the keyboard focus.
    /// Chrome takes them there, so a window behind others can be used while the
    /// user, or another task in a window of the same profile, types elsewhere.
    fn typed_directly(&self, win: &X11WindowInfo) -> CuaResult<bool> {
        Ok(takes_keys(win) && !self.foreground(win)?)
    }

    /// Chrome ignores keys until it believes its window has the focus.
    fn announce_focus(&self, win: &X11WindowInfo) -> CuaResult<()> {
        let event = FocusInEvent {
            response_type: FOCUS_IN_EVENT,
            detail: NotifyDetail::NONLINEAR,
            sequence: 0,
            event: win.window,
            mode: NotifyMode::NORMAL,
        };
        self.conn
            .send_event(false, win.window, EventMask::NO_EVENT, event)
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        std::thread::sleep(Duration::from_millis(60));
        Ok(())
    }

    /// One key for one window. The event says which modifiers are down, so keys
    /// that someone holds on the real keyboard do not change it.
    fn tap_window(
        &self,
        win: &X11WindowInfo,
        code: u8,
        modifiers: &[(u8, KeyButMask)],
    ) -> CuaResult<()> {
        let mut state = 0u16;
        let send = |kind: u8, code: u8, state: u16| {
            let event = KeyPressEvent {
                response_type: kind,
                detail: code,
                sequence: 0,
                time: 0,
                root: self.root,
                event: win.window,
                child: 0,
                root_x: 0,
                root_y: 0,
                event_x: 0,
                event_y: 0,
                state: state.into(),
                same_screen: true,
            };
            self.conn
                .send_event(false, win.window, EventMask::NO_EVENT, event)
                .map_err(uncertain)?
                .check()
                .map_err(uncertain)
        };
        for &(modifier, mask) in modifiers {
            send(KEY_PRESS, modifier, state)?;
            state |= u16::from(mask);
        }
        send(KEY_PRESS, code, state)?;
        send(KEY_RELEASE, code, state)?;
        for &(modifier, mask) in modifiers.iter().rev() {
            send(KEY_RELEASE, modifier, state)?;
            state &= !u16::from(mask);
        }
        Ok(())
    }

    /// Press and release one key. Every modifier that went down comes up again.
    fn tap(&self, code: u8, modifiers: &[u8]) -> CuaResult<()> {
        let key = |kind, code| {
            self.fake_input(kind, code, 0, 0).map_err(|_| {
                CuaError::UncertainDelivery("typing not confirmed; do not replay".into())
            })
        };
        let mut sent = Ok(());
        let mut down = 0;
        for &modifier in modifiers {
            sent = key(KEY_PRESS, modifier);
            if sent.is_err() {
                break;
            }
            down += 1;
        }
        if sent.is_ok() {
            sent = key(KEY_PRESS, code).and(key(KEY_RELEASE, code));
        }
        for &modifier in modifiers[..down].iter().rev() {
            sent = sent.and(key(KEY_RELEASE, modifier));
        }
        sent
    }

    /// Type text into the window, which gets the focus first unless it takes keys
    /// directly. The focus is checked again before every key, so nothing lands
    /// elsewhere when the user switches windows.
    pub fn type_text(&self, app: &str, id: Option<&str>, text: &str) -> CuaResult<()> {
        let total = text.chars().count();
        if total == 0 || total > MAX_TYPED {
            return Err(CuaError::InvalidArgument(format!(
                "text must have 1 to {MAX_TYPED} characters, not {total}; use setValue, a file or several calls for more"
            )));
        }
        let keysyms = text
            .chars()
            .map(|c| char_keysym(c).or_else(|| control_keysym(c)))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                CuaError::InvalidArgument(
                    "text has a control character; use pressKey for keys".into(),
                )
            })?;
        let map = self.keymap()?;
        let shift = map.modifier(SHIFT)?;
        let found = self.resolve_x11_window(app, id)?;
        if !takes_keys(&found) {
            self.activate(&found)?;
        }
        let win = self.resolve_x11_window(app, Some(&found.summary.window_id))?;
        // A window that gets the real focus and loses it again has to be told anew.
        let mut told = false;
        let mut typed = 0;
        while typed < total {
            // Characters outside the layout, such as Chinese, borrow unused keys.
            let (end, borrowed) = map.next_run(&keysyms, typed);
            if end == typed {
                return Err(CuaError::Unsupported(partly(
                    typed,
                    total,
                    "the keyboard layout has no unused key for the next character",
                )));
            }
            let extra = BorrowedKeys::map(self, &map, &borrowed)?;
            for &keysym in &keysyms[typed..end] {
                let stroke = map.stroke(keysym).or_else(|| {
                    let (code, _) = borrowed.iter().find(|(_, sym)| *sym == keysym)?;
                    Some((*code, false))
                });
                let (code, shifted) = stroke.ok_or_else(|| xerr("no key for a character"))?;
                let modifiers: &[u8] = if shifted { &[shift] } else { &[] };
                // A title may change while typing, for example in a terminal.
                let sent = self.refreshed(&win).and_then(|live| {
                    if self.typed_directly(&live)? {
                        if !told {
                            self.announce_focus(&live)?;
                            told = true;
                        }
                        let shift: &[_] = if shifted {
                            &[(shift, KeyButMask::SHIFT)]
                        } else {
                            &[]
                        };
                        return self.tap_window(&live, code, shift);
                    }
                    told = false;
                    self.wait_for_release()?;
                    let live = self.refreshed(&live)?;
                    self.guarded_keys(&live, false, || self.tap(code, modifiers))
                });
                if let Err(err) = sent {
                    let _ = self.conn.ungrab_server().map(|cookie| cookie.check());
                    return Err(if typed == 0 {
                        err
                    } else {
                        CuaError::UncertainDelivery(partly(typed, total, &err.to_string()))
                    });
                }
                typed += 1;
                std::thread::sleep(key_interval(&win.instance, !borrowed.is_empty()));
            }
            drop(extra);
        }
        Ok(())
    }

    /// The same window as it is now.
    fn refreshed(&self, win: &X11WindowInfo) -> CuaResult<X11WindowInfo> {
        self.info(win.window, self.active()? == Some(win.window))?
            .filter(|live| live.summary.window_id == win.summary.window_id)
            .ok_or_else(|| CuaError::StaleElement("the X11 window is gone".into()))
    }

    /// Press one key or combination in the window, focused first as for typing.
    pub fn press_key(&self, app: &str, id: Option<&str>, spec: &str) -> CuaResult<()> {
        let chord = parse_key_chord(spec)?;
        refuse_desktop_shortcut(&chord)?;
        let keysym = named_keysym(&chord.key)
            .ok_or_else(|| CuaError::InvalidArgument(format!("unknown key '{}'", chord.key)))?;
        let map = self.keymap()?;
        let (code, shifted) = map.stroke(keysym).ok_or_else(|| {
            CuaError::Unsupported(format!("the keyboard layout has no key for '{}'", chord.key))
        })?;
        let mut modifiers = Vec::new();
        for (wanted, which, mask) in [
            (chord.ctrl, CONTROL, KeyButMask::CONTROL),
            (chord.alt, ALT, KeyButMask::MOD1),
            (chord.shift || shifted, SHIFT, KeyButMask::SHIFT),
        ] {
            if wanted {
                modifiers.push((map.modifier(which)?, mask));
            }
        }
        let found = self.resolve_x11_window(app, id)?;
        if found.menu {
            if !modifiers.is_empty()
                || !matches!(keysym, 0xff0d | 0xff1b | 0xff50..=0xff54 | 0xff57 | 0x61..=0x7a)
            {
                return Err(CuaError::SafetyDenied(
                    "Use only menu navigation keys or a mnemonic letter".into(),
                ));
            }
            return self.guarded_keys(&found, true, || self.tap(code, &[]));
        }
        if self.typed_directly(&found)? {
            self.announce_focus(&found)?;
            return self.tap_window(&found, code, &modifiers);
        }
        self.activate(&found)?;
        self.wait_for_release()?;
        let win = self.resolve_x11_window(app, Some(&found.summary.window_id))?;
        let modifiers: Vec<u8> = modifiers.iter().map(|(code, _)| *code).collect();
        self.guarded_keys(&win, false, || self.tap(code, &modifiers))
    }
}

/// Shift, Control, Mod1 and Mod3 to Mod5, and the mouse buttons: down only while held.
const HELD: u16 = 0x1fed;
const RELEASE_WAIT: Duration = Duration::from_millis(1500);

/// Why the keyboard would not type the plain characters now. Num Lock is fine.
fn held_reason(mask: u16) -> Option<&'static str> {
    if mask & u16::from(KeyButMask::LOCK) != 0 {
        Some("Caps Lock is on")
    } else if mask & 0x1f00 != 0 {
        Some("a mouse button is held down")
    } else if mask & HELD != 0 {
        Some("a modifier key such as Shift or Ctrl is held down")
    } else if mask & 0x6000 != 0 {
        Some("another keyboard layout is active")
    } else {
        None
    }
}

/// Longest text typed in one call; at one key per `KEY_INTERVAL` this takes
/// about half a minute.
const MAX_TYPED: usize = 2000;
/// Terminal programs take faster input for a paste.
const KEY_INTERVAL: Duration = Duration::from_millis(12);
const BROWSER_KEY_INTERVAL: Duration = Duration::from_millis(1);

/// The pause after a key. Chrome queues keys and never takes them for a paste.
/// A borrowed key must be read before it changes back, so those stay slow.
fn key_interval(instance: &str, borrowed: bool) -> Duration {
    if is_chromium(instance) && !borrowed {
        BROWSER_KEY_INTERVAL
    } else {
        KEY_INTERVAL
    }
}
/// How long applications get to pick up, and to finish with, borrowed keys.
const KEYMAP_SETTLE: Duration = Duration::from_millis(120);
const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
const SHIFT: usize = 0;
const CONTROL: usize = 1;
const ALT: usize = 2;

fn partly(typed: usize, total: usize, reason: &str) -> String {
    format!("typed {typed} of {total} characters, then stopped: {reason}. Check the field before continuing; do not replay the whole text")
}

/// The keyboard layout: `per_code` keysyms for each keycode from `min`.
struct Keymap {
    min: u8,
    per_code: usize,
    keysyms: Vec<u32>,
    modifiers: [Option<u8>; 3],
}

impl Keymap {
    fn modifier(&self, which: usize) -> CuaResult<u8> {
        self.modifiers[which]
            .ok_or_else(|| xerr("the keyboard layout lacks a modifier key this needs"))
    }

    fn rows(&self) -> impl Iterator<Item = (u8, &[u32])> {
        (self.min..=u8::MAX).zip(self.keysyms.chunks(self.per_code.max(1)))
    }

    /// Keycode and Shift state for a keysym.
    fn stroke(&self, keysym: u32) -> Option<(u8, bool)> {
        [false, true].into_iter().find_map(|shifted| {
            self.rows()
                .find(|(_, row)| {
                    let own = row.get(usize::from(shifted)).copied().unwrap_or(0);
                    // A letter listed alone stands for both cases.
                    let implied = shifted && own == 0 && upper(row[0]) == Some(keysym);
                    own == keysym || implied
                })
                .map(|(code, _)| (code, shifted))
        })
    }

    /// The end of the longest run from `start` that this layout and its unused
    /// keys can type, with the keysym each unused key takes.
    fn next_run(&self, keysyms: &[u32], start: usize) -> (usize, Vec<(u8, u32)>) {
        let mut free = self
            .rows()
            .filter(|(_, row)| row.iter().all(|&sym| sym == 0))
            .map(|(code, _)| code);
        let mut borrowed: Vec<(u8, u32)> = Vec::new();
        for (offset, &keysym) in keysyms[start..].iter().enumerate() {
            if self.stroke(keysym).is_some() || borrowed.iter().any(|(_, sym)| *sym == keysym) {
                continue;
            }
            match free.next() {
                Some(code) => borrowed.push((code, keysym)),
                None => return (start + offset, borrowed),
            }
        }
        (keysyms.len(), borrowed)
    }
}

/// Unused keys that carry other characters until this is dropped.
struct BorrowedKeys<'a> {
    x: &'a X11,
    per_code: u8,
    codes: Vec<u8>,
}

impl<'a> BorrowedKeys<'a> {
    fn map(x: &'a X11, map: &Keymap, keys: &[(u8, u32)]) -> CuaResult<Self> {
        let mut this = Self {
            x,
            per_code: map.per_code.try_into().map_err(xerr)?,
            codes: Vec::new(),
        };
        for &(code, keysym) in keys {
            this.codes.push(code);
            this.set(code, keysym)?;
        }
        if !keys.is_empty() {
            std::thread::sleep(KEYMAP_SETTLE);
        }
        Ok(this)
    }

    fn set(&self, code: u8, keysym: u32) -> CuaResult<()> {
        self.x
            .conn
            .change_keyboard_mapping(
                1,
                code,
                self.per_code,
                &vec![keysym; self.per_code.into()],
            )
            .map_err(xerr)?
            .check()
            .map_err(xerr)
    }
}

impl Drop for BorrowedKeys<'_> {
    fn drop(&mut self) {
        if self.codes.is_empty() {
            return;
        }
        // The application looks a key up when it gets to the event.
        std::thread::sleep(KEYMAP_SETTLE);
        for &code in &self.codes {
            let _ = self.set(code, 0);
        }
    }
}

fn char_keysym(c: char) -> Option<u32> {
    match c as u32 {
        latin @ (0x20..=0x7e | 0xa0..=0xff) => Some(latin),
        0..=0x9f => None,
        other => Some(0x0100_0000 | other),
    }
}

fn control_keysym(c: char) -> Option<u32> {
    match c {
        '\n' => Some(0xff0d),
        '\t' => Some(0xff09),
        _ => None,
    }
}

fn upper(keysym: u32) -> Option<u32> {
    let lower = char::from_u32(keysym).filter(char::is_ascii_lowercase)?;
    Some(lower.to_ascii_uppercase() as u32)
}

fn named_keysym(key: &str) -> Option<u32> {
    let lower = key.trim().to_ascii_lowercase();
    if let Some(n) = lower
        .strip_prefix('f')
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| (1..=12).contains(n))
    {
        return Some(0xffbd + n);
    }
    Some(match lower.as_str() {
        "return" | "enter" => 0xff0d,
        "escape" | "esc" => 0xff1b,
        "tab" => 0xff09,
        "backspace" | "back" => 0xff08,
        "delete" | "del" => 0xffff,
        "insert" | "ins" => 0xff63,
        "space" => 0x20,
        "home" => 0xff50,
        "left" | "arrowleft" => 0xff51,
        "up" | "arrowup" => 0xff52,
        "right" | "arrowright" => 0xff53,
        "down" | "arrowdown" => 0xff54,
        "page_up" | "pageup" | "prior" => 0xff55,
        "page_down" | "pagedown" | "next" => 0xff56,
        "end" => 0xff57,
        "plus" => 0x2b,
        "minus" => 0x2d,
        "equal" => 0x3d,
        "comma" => 0x2c,
        "period" => 0x2e,
        "semicolon" => 0x3b,
        "slash" => 0x2f,
        "backslash" => 0x5c,
        "backquote" | "grave" => 0x60,
        "quote" => 0x27,
        "bracketleft" => 0x5b,
        "bracketright" => 0x5d,
        _ => {
            let mut chars = key.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                return None;
            };
            // Ctrl+C means the C key; Shift is asked for by name.
            return char_keysym(c.to_ascii_lowercase());
        }
    })
}

/// Combinations that the desktop takes itself never reach the window.
fn refuse_desktop_shortcut(chord: &KeyChord) -> CuaResult<()> {
    let key = chord.key.to_ascii_lowercase();
    let function = key.strip_prefix('f').is_some_and(|n| n.parse::<u8>().is_ok());
    let console = chord.ctrl
        && chord.alt
        && (function || matches!(key.as_str(), "delete" | "del" | "backspace" | "back"));
    let switcher = chord.alt && matches!(key.as_str(), "tab" | "escape" | "esc" | "space");
    if chord.meta || console || switcher {
        return Err(CuaError::SafetyDenied(format!(
            "'{}' with these modifiers belongs to the desktop, not to the window; nothing was pressed",
            chord.key
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_browser_takes_quick_keys_and_never_borrowed_ones() {
        assert_eq!(key_interval("google-chrome (/p/a)", false), BROWSER_KEY_INTERVAL);
        assert_eq!(key_interval("google-chrome", true), KEY_INTERVAL);
        assert_eq!(key_interval("xfce4-terminal", false), KEY_INTERVAL);
    }

    #[test]
    fn atspi_root_property_requires_one_complete_string() {
        let reply = GetPropertyReply {
            type_: AtomEnum::STRING.into(),
            format: 8,
            value: b"unix:path=/bus\0".to_vec(),
            ..Default::default()
        };
        assert_eq!(
            bus_property(reply.clone()).as_deref(),
            Some("unix:path=/bus")
        );
        for value in [b"".as_slice(), b"a\0b", b"a\n", b"\xff"] {
            assert!(bus_property(GetPropertyReply {
                value: value.to_vec(),
                ..reply.clone()
            })
            .is_none());
        }
        assert!(bus_property(GetPropertyReply {
            bytes_after: 1,
            ..reply.clone()
        })
        .is_none());
        assert!(bus_property(GetPropertyReply {
            format: 32,
            ..reply.clone()
        })
        .is_none());
        assert!(bus_property(GetPropertyReply {
            type_: AtomEnum::ATOM.into(),
            ..reply
        })
        .is_none());
    }

    fn property32(kind: AtomEnum, values: &[u32]) -> GetPropertyReply {
        GetPropertyReply {
            type_: kind.into(),
            format: 32,
            value_len: values.len() as u32,
            value: values.iter().flat_map(|v| v.to_ne_bytes()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn missing_client_list_requires_live_wm_and_advertised_support() {
        let absent = GetPropertyReply::default();
        let wm = property32(AtomEnum::WINDOW, &[20]);
        let supported = property32(AtomEnum::ATOM, &[41, 42]);
        let read = |root: &GetPropertyReply, child: &GetPropertyReply, atoms: &GetPropertyReply| {
            client_ids(10, 42, &absent, |win, name, kind| match (win, name, kind) {
                (10, b"_NET_SUPPORTING_WM_CHECK", AtomEnum::WINDOW) => Ok(root.clone()),
                (20, b"_NET_SUPPORTING_WM_CHECK", AtomEnum::WINDOW) => Ok(child.clone()),
                (10, b"_NET_SUPPORTED", AtomEnum::ATOM) => Ok(atoms.clone()),
                _ => panic!("unexpected property request"),
            })
            .map(|ids| ids.count())
        };
        assert_eq!(read(&wm, &wm, &supported).unwrap(), 0);
        assert!(read(&absent, &absent, &supported).is_err());
        assert!(read(&wm, &absent, &supported).is_err());
        let other = property32(AtomEnum::WINDOW, &[21]);
        assert!(read(&wm, &other, &supported).is_err());
        assert!(read(&wm, &wm, &property32(AtomEnum::ATOM, &[41])).is_err());
        assert!(read(&wm, &wm, &property32(AtomEnum::WINDOW, &[42])).is_err());
        assert!(read(&property32(AtomEnum::CARDINAL, &[20]), &wm, &supported).is_err());
    }

    #[test]
    fn present_client_list_never_uses_wm_fallback() {
        let read = |list: &GetPropertyReply| {
            client_ids(10, 42, list, |_, _, _| panic!("unexpected WM check"))
                .map(|ids| ids.collect::<Vec<_>>())
        };
        let list = property32(AtomEnum::WINDOW, &[7, 8]);
        assert_eq!(read(&list).unwrap(), [7, 8]);
        assert!(read(&property32(AtomEnum::WINDOW, &[])).unwrap().is_empty());
        assert!(read(&property32(AtomEnum::CARDINAL, &[])).is_err());
        assert!(read(&GetPropertyReply { format: 8, ..list }).is_err());
    }

    pub(super) fn window(pid: u32, id: &str) -> X11WindowInfo {
        X11WindowInfo {
            window: 5,
            menu: false,
            instance: "browser".into(),
            frame: Rect::default(),
            ambiguous_geometry: false,
            shared_position: false,
            summary: WindowSummary {
                pid,
                title: "Duplicate".into(),
                app_name: "Google-chrome".into(),
                window_id: id.into(),
                focused: false,
                layer: None,
                minimized: false,
                bounds: Rect::default(),
            },
        }
    }
    #[test]
    fn class_pid_and_window_must_agree() {
        assert_eq!(
            wm_class("browser\0Google-chrome\0"),
            ("browser", "Google-chrome")
        );
        let wins = vec![window(11, "a"), window(22, "b"), window(22, "c")];
        for q in ["browser", "Google Chrome", "22", "Duplicate"] {
            assert!(matches!(
                select(wins.clone(), q, None),
                Err(CuaError::InvalidArgument(_))
            ));
        }
        assert_eq!(
            select(wins.clone(), "11", None).unwrap().summary.window_id,
            "a"
        );
        assert_eq!(
            select(wins.clone(), "22", Some("c"))
                .unwrap()
                .summary
                .window_id,
            "c"
        );
        for (app, id) in [
            ("11", "b"),
            ("22", "stale"),
            ("22", ""),
            ("Google", "c"),
            ("0", "b"),
        ] {
            assert!(select(wins.clone(), app, Some(id)).is_err());
        }
    }

    /// Keycodes 8 to 12: a/A, 1/!, space, and two unused keys. Two columns each.
    fn keymap() -> Keymap {
        Keymap {
            min: 8,
            per_code: 2,
            keysyms: vec![0x61, 0x41, 0x31, 0x21, 0x20, 0, 0, 0, 0, 0],
            modifiers: [Some(50), None, None],
        }
    }

    #[test]
    fn characters_map_to_keys_of_the_layout() {
        let map = keymap();
        let keys = |text: &str| {
            text.chars()
                .map(|c| map.stroke(char_keysym(c)?))
                .collect::<Option<Vec<_>>>()
        };
        assert_eq!(
            keys("aA1! ").unwrap(),
            [(8, false), (8, true), (9, false), (9, true), (10, false)]
        );
        for text in ["ab", "a\n", "a\t", "\0", "密"] {
            assert!(keys(text).is_none(), "{text:?}");
        }
        let empty = Keymap {
            per_code: 0,
            keysyms: Vec::new(),
            ..keymap()
        };
        assert!(empty.stroke(0x61).is_none());
        // Some layouts list a letter once for both cases.
        let single = Keymap {
            keysyms: vec![0x61, 0],
            ..keymap()
        };
        assert_eq!(single.stroke(0x41), Some((8, true)));
        assert!(map.modifier(SHIFT).is_ok() && map.modifier(CONTROL).is_err());
    }

    #[test]
    fn characters_outside_the_layout_borrow_unused_keys() {
        let map = keymap();
        let syms: Vec<u32> = "a中文中试".chars().filter_map(char_keysym).collect();
        let (end, borrowed) = map.next_run(&syms, 0);
        assert_eq!((end, borrowed), (4, vec![(11, syms[1]), (12, syms[2])]));
        let (end, borrowed) = map.next_run(&syms, end);
        assert_eq!((end, borrowed), (5, vec![(11, syms[4])]));
    }

    #[test]
    fn only_chromium_windows_take_keys_directly() {
        for name in [
            "google-chrome",
            "Google-chrome",
            "google-chrome (/tmp/p)",
            "chromium",
        ] {
            assert!(is_chromium(name), "{name}");
        }
        for name in [
            "",
            "xterm",
            "xfce4-terminal",
            "code",
            "google-chrome-helper",
        ] {
            assert!(!is_chromium(name), "{name}");
        }
    }

    #[test]
    fn key_names_and_desktop_shortcuts() {
        for (key, keysym) in [
            ("Enter", 0xff0d),
            ("F12", 0xffc9),
            ("ArrowUp", 0xff52),
            ("C", 0x63),
            ("f", 0x66),
            ("+", 0x2b),
        ] {
            assert_eq!(named_keysym(key), Some(keysym), "{key}");
        }
        for key in ["F13", "Ctr", "", "\n"] {
            assert!(named_keysym(key).is_none(), "{key:?}");
        }
        let check = |spec: &str| refuse_desktop_shortcut(&parse_key_chord(spec).unwrap());
        for spec in ["Super+L", "Alt+Tab", "Ctrl+Alt+F2", "Ctrl+Alt+Delete"] {
            assert!(check(spec).is_err(), "{spec}");
        }
        for spec in ["Ctrl+C", "Shift+Tab", "Alt+F", "Ctrl+Shift+V", "F5"] {
            assert!(check(spec).is_ok(), "{spec}");
        }
    }

    #[test]
    fn a_grab_names_the_open_menu_without_control_characters() {
        assert_eq!(grab_message("held", None), "held");
        let text = grab_message("held", Some("Xfce4-panel\n".into()));
        assert!(text.starts_with("held. A menu of \"Xfce4-panel\" is open"), "{text}");
    }

    #[test]
    fn pointer_never_wraps_or_leaves_client() {
        let bounds = Rect {
            x: 32000,
            y: 0,
            width: 900,
            height: 600,
        };
        for p in [(-1, 0), (0, 600), (800, 5), (i32::MAX, 1)] {
            assert!(absolute(bounds, p).is_err());
        }
    }
}
