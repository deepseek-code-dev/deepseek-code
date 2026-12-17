use crate::contract::{
    encode_bgra_to_png, is_denied_password_manager, CuaError, CuaResult, Rect, ScreenshotPayload,
    WindowSummary,
};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, GetPropertyReply, GrabMode,
    GrabStatus, ImageFormat, KeyButMask, MapState, Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use zeroize::Zeroizing;

/// How long the window manager may take to focus and raise a window.
const ACTIVATE_TIMEOUT: Duration = Duration::from_millis(1500);

pub(super) struct X11 {
    conn: RustConnection,
    root: Window,
    display: String,
}

#[derive(Debug, Clone)]
pub(super) struct X11WindowInfo {
    window: Window,
    instance: String,
    pub summary: WindowSummary,
    pub frame: Rect,
    pub ambiguous_geometry: bool,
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
            || self.summary.title.eq_ignore_ascii_case(q)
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

fn xerr(e: impl std::fmt::Display) -> CuaError {
    CuaError::Platform(format!("X11: {e}"))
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

    fn active(&self) -> CuaResult<Option<Window>> {
        let active = self.property(
            self.root,
            self.atom(b"_NET_ACTIVE_WINDOW")?,
            AtomEnum::WINDOW,
        )?;
        Ok(active.value32().and_then(|mut v| v.next()))
    }

    fn info(&self, win: Window, focused: bool) -> CuaResult<Option<X11WindowInfo>> {
        let pid = self
            .property(win, self.atom(b"_NET_WM_PID")?, AtomEnum::CARDINAL)?
            .value32()
            .and_then(|mut v| v.next())
            .unwrap_or_default();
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
            instance: instance.into(),
            frame,
            ambiguous_geometry: false,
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
        for win in ids {
            if let Some(info) = self.info(win, Some(win) == active)? {
                windows.push(info);
            }
        }
        for i in 0..windows.len() {
            let w = &windows[i];
            windows[i].ambiguous_geometry = windows.iter().any(|other| {
                w.window != other.window
                    && w.summary.pid == other.summary.pid
                    && [w.frame, w.summary.bounds]
                        .iter()
                        .any(|r| *r == other.frame || *r == other.summary.bounds)
                    && w.summary.title == other.summary.title
            });
        }
        Ok(windows)
    }

    pub fn resolve_x11_window(&self, app: &str, id: Option<&str>) -> CuaResult<X11WindowInfo> {
        select(self.list_x11_windows()?, app, id)
    }

    pub fn recheck(&self, expected: &X11WindowInfo) -> CuaResult<()> {
        let live = self.resolve_x11_window(
            &expected.summary.pid.to_string(),
            Some(&expected.summary.window_id),
        )?;
        if live.summary.bounds != expected.summary.bounds
            || live.summary.title != expected.summary.title
            || live.frame != expected.frame
            || live.ambiguous_geometry != expected.ambiguous_geometry
        {
            return Err(CuaError::StaleElement(
                "X11 window changed; observe again".into(),
            ));
        }
        Ok(())
    }

    pub fn capture(&self, win: &X11WindowInfo) -> CuaResult<ScreenshotPayload> {
        let bounds = win.summary.bounds;
        if win.summary.minimized || !bounds.meets_screenshot_threshold() {
            return Err(xerr("window is unmapped or too small"));
        }
        let (width, height) = (bounds.width as u16, bounds.height as u16);
        let conn = &self.conn;
        // GetImage on an obscured, unredirected drawable can expose the covering window.
        // Use the client's own backing pixmap. The short-lived connection owns both resources.
        conn.composite_query_version(0, 4)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        conn.composite_redirect_window(win.window, Redirect::AUTOMATIC)
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        let pixmap = conn.generate_id().map_err(xerr)?;
        conn.composite_name_window_pixmap(win.window, pixmap)
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        // On a non-composited desktop the newly redirected backing store only
        // contains visible regions until the client handles its Expose events.
        std::thread::sleep(std::time::Duration::from_millis(120));
        self.recheck(win)?;
        let img = conn
            .get_image(ImageFormat::Z_PIXMAP, pixmap, 0, 0, width, height, u32::MAX)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        let png_bytes = encode_bgra_to_png(width.into(), height.into(), &img.data)?;
        Ok(ScreenshotPayload {
            png_bytes,
            width: width.into(),
            height: height.into(),
            mime_type: "image/png".into(),
        })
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

    fn visible_point(&self, win: &X11WindowInfo, p: Point) -> CuaResult<(i16, i16)> {
        let (x, y) = absolute(win.summary.bounds, p)?;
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
            "X11 target point is covered or off screen".into(),
        ))
    }

    /// Ask the window manager to show, raise and focus the window, as a taskbar
    /// click does. Nothing is sent to the application itself.
    pub fn activate(&self, win: &X11WindowInfo) -> CuaResult<()> {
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

    /// Hold the server so that nothing can move focus between this check and the input.
    fn grab_focused(&self, win: &X11WindowInfo) -> CuaResult<()> {
        self.conn
            .grab_server()
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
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
        self.activate(&found)?;
        let win = self.resolve_x11_window(app, Some(&found.summary.window_id))?;
        let conn = &self.conn;
        // Keep the final checks and input together. No async work under this short server grab;
        // dropping this dedicated connection releases the grab on every error path.
        self.grab_focused(&win)?;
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
        if conn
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
            .status
            != GrabStatus::SUCCESS
        {
            return Err(CuaError::SafetyDenied("X11 pointer is grabbed".into()));
        }
        conn.ungrab_pointer(0u32)
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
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
            send(4, button, x, y)?;
            let motion = end.map(|(ex, ey)| send(6, 0, ex, ey)).transpose();
            let release = send(5, button, x, y);
            motion
                .and(release)
                .map_err(|e| CuaError::UncertainDelivery(e.to_string()))?;
        }
        conn.ungrab_server().map_err(xerr)?.check().map_err(xerr)
    }

    /// The process that owns the window's connection, as the X server sees it.
    /// `_NET_WM_PID` is only what the application says about itself.
    pub fn client_pid(&self, win: &X11WindowInfo) -> CuaResult<u32> {
        self.conn.res_query_version(1, 2).map_err(xerr)?;
        let reply = self
            .conn
            .res_query_client_ids(&[ClientIdSpec {
                client: win.window,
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
        let conn = &self.conn;
        let setup = conn.setup();
        let count = setup.max_keycode - setup.min_keycode + 1;
        let map = conn
            .get_keyboard_mapping(setup.min_keycode, count)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        let modifiers = conn
            .get_modifier_mapping()
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        let shift = modifiers
            .keycodes
            .iter()
            .take(modifiers.keycodes_per_modifier().into())
            .copied()
            .find(|&code| code != 0)
            .ok_or_else(|| xerr("no Shift key in the keyboard layout"))?;
        let keys = key_strokes(
            setup.min_keycode,
            map.keysyms_per_keycode.into(),
            &map.keysyms,
            text,
        )
        .ok_or_else(|| {
            CuaError::Unsupported(
                "the value has a character the current keyboard layout cannot type; nothing was typed"
                    .into(),
            )
        })?;

        self.grab_focused(win)?;
        let held = u16::from(
            conn.query_pointer(win.window)
                .map_err(xerr)?
                .reply()
                .map_err(xerr)?
                .mask,
        );
        // Caps Lock, a held modifier or a second layout would change the characters.
        if held & !u16::from(KeyButMask::MOD2) != 0 {
            return Err(CuaError::SafetyDenied(
                "Caps Lock, a modifier, a button or another keyboard layout is active; nothing was typed"
                    .into(),
            ));
        }
        let grabbed = conn
            .grab_keyboard(false, win.window, 0u32, GrabMode::ASYNC, GrabMode::ASYNC)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?
            .status
            != GrabStatus::SUCCESS;
        if grabbed {
            return Err(CuaError::SafetyDenied(
                "another program holds the keyboard; nothing was typed".into(),
            ));
        }
        conn.ungrab_keyboard(0u32)
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        let key = |kind, code| {
            self.fake_input(kind, code, 0, 0).map_err(|_| {
                CuaError::UncertainDelivery("typing not confirmed; do not replay".into())
            })
        };
        for &(code, shifted) in keys.iter() {
            if shifted {
                key(KEY_PRESS, shift)?;
            }
            let typed = key(KEY_PRESS, code).and(key(KEY_RELEASE, code));
            if shifted {
                key(KEY_RELEASE, shift)?;
            }
            typed?;
        }
        conn.ungrab_server().map_err(xerr)?.check().map_err(xerr)
    }
}

const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;

/// Keycode and Shift state for each character, or `None` if any cannot be typed.
fn key_strokes(
    min_keycode: u8,
    per_code: usize,
    keysyms: &[u32],
    text: &str,
) -> Option<Zeroizing<Vec<(u8, bool)>>> {
    if per_code == 0 {
        return None;
    }
    let mut keys = Zeroizing::new(Vec::with_capacity(text.len()));
    for c in text.chars() {
        let keysym = match c as u32 {
            latin @ (0x20..=0x7e | 0xa0..=0xff) => latin,
            0..=0x9f => return None,
            other => 0x0100_0000 | other,
        };
        let stroke = [false, true].into_iter().find_map(|shifted| {
            keysyms
                .chunks(per_code)
                .position(|row| row.get(usize::from(shifted)) == Some(&keysym))
                .map(|index| (index, shifted))
        });
        let (index, shifted) = stroke?;
        keys.push((min_keycode.checked_add(index.try_into().ok()?)?, shifted));
    }
    Some(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn window(pid: u32, id: &str) -> X11WindowInfo {
        X11WindowInfo {
            window: 5,
            instance: "browser".into(),
            frame: Rect::default(),
            ambiguous_geometry: false,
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

    #[test]
    fn secret_is_typed_completely_or_not_at_all() {
        // Keycodes 8 to 10: a/A, 1/!, space. Two columns each.
        let map = [0x61, 0x41, 0x31, 0x21, 0x20, 0];
        let keys = |text: &str| key_strokes(8, 2, &map, text).map(|keys| keys.to_vec());
        assert_eq!(
            keys("aA1! ").unwrap(),
            [(8, false), (8, true), (9, false), (9, true), (10, false)]
        );
        for text in ["ab", "a\n", "a\t", "\0", "密"] {
            assert!(keys(text).is_none(), "{text:?}");
        }
        assert!(key_strokes(8, 0, &[], "a").is_none());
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
