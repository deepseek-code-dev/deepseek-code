use super::*;

fn contains(area: Rect, frame: Rect) -> bool {
    frame.x >= area.x
        && frame.y >= area.y
        && frame.x + frame.width <= area.x + area.width
        && frame.y + frame.height <= area.y + area.height
}

impl X11 {
    fn screen(&self) -> CuaResult<Rect> {
        // RandR can change the root dimensions after the connection opens.
        let root = self
            .conn
            .get_geometry(self.root)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        Ok(Rect {
            x: 0,
            y: 0,
            width: root.width.into(),
            height: root.height.into(),
        })
    }

    pub(super) fn screen_point(&self, win: &X11WindowInfo, p: Point) -> CuaResult<(i16, i16)> {
        let bounds = win.summary.bounds;
        if !(0..bounds.width).contains(&p.0) || !(0..bounds.height).contains(&p.1) {
            return Err(CuaError::InvalidArgument(format!(
                "the point ({}, {}) is outside the {}x{} window, so nothing was sent; scroll it into view or use a locator, which does that",
                p.0, p.1, bounds.width, bounds.height
            )));
        }
        let (x, y) = (bounds.x + p.0, bounds.y + p.1);
        let screen = self.screen()?;
        if !(0..screen.width).contains(&x) || !(0..screen.height).contains(&y) {
            let next = if win.menu {
                "Use menu navigation keys instead."
            } else {
                "Bind this windowId, call await app.fitWindow(), then getScreenshot() and locate the point again."
            };
            return Err(CuaError::SafetyDenied(format!(
                "X11 point ({x},{y}) is off screen; window {}x{} at ({},{}), screen {}x{}. {next}",
                bounds.width, bounds.height, bounds.x, bounds.y, screen.width, screen.height
            )));
        }
        absolute(bounds, p)
    }

    fn work_area(&self) -> CuaResult<Rect> {
        let cardinals =
            |name: &[u8]| self.property(self.root, self.atom(name)?, AtomEnum::CARDINAL);
        let desktop = cardinals(b"_NET_CURRENT_DESKTOP")?
            .value32()
            .and_then(|mut v| v.next())
            .ok_or_else(|| xerr("missing current desktop"))?;
        let values = cardinals(b"_NET_WORKAREA")?;
        let area = values
            .value32()
            .into_iter()
            .flatten()
            .skip((desktop as usize).saturating_mul(4))
            .take(4)
            .map(|v| v as i32)
            .collect::<Vec<_>>();
        if let &[x, y, width, height] = area.as_slice() {
            let screen = self.screen()?;
            if width > 0
                && height > 0
                && x >= 0
                && y >= 0
                && x <= screen.width - width
                && y <= screen.height - height
            {
                return Ok(Rect {
                    x,
                    y,
                    width,
                    height,
                });
            }
        }
        Err(xerr("missing or invalid EWMH work area"))
    }

    fn fit_target(&self, app: &str, id: &str) -> CuaResult<X11WindowInfo> {
        let win = self.resolve_x11_window(app, Some(id))?;
        if win.menu
            || win.summary.minimized
            || self.client_pid(&win)? != win.summary.pid
            || self
                .conn
                .get_window_attributes(win.window)
                .map_err(xerr)?
                .reply()
                .map_err(xerr)?
                .override_redirect
        {
            return Err(CuaError::SafetyDenied(
                "fitWindow requires a visible managed window with verified owner".into(),
            ));
        }
        let exe = std::fs::read_link(format!("/proc/{}/exe", win.summary.pid)).map_err(xerr)?;
        if is_denied_password_manager(&exe.to_string_lossy()) {
            return Err(CuaError::SafetyDenied(
                "Cannot resize a password manager".into(),
            ));
        }
        Ok(win)
    }

    pub(in crate::platform::linux) fn fit_window(&self, app: &str, id: &str) -> CuaResult<Rect> {
        let win = self.fit_target(app, id)?;
        let area = self.work_area()?;
        let frame = win.frame;
        let bounds = win.summary.bounds;
        if contains(area, frame) {
            return Ok(bounds);
        }
        // NorthWestGravity positions the decorated frame, but sizes are client units.
        let width = frame.width.min(area.width);
        let height = frame.height.min(area.height);
        let x = frame.x.clamp(area.x, area.x + area.width - width);
        let y = frame.y.clamp(area.y, area.y + area.height - height);
        let w = width - (frame.width - bounds.width);
        let h = height - (frame.height - bounds.height);
        if w <= 0 || h <= 0 {
            return Err(xerr("work area too small for window frame"));
        }
        let move_resize = self.atom(b"_NET_MOVERESIZE_WINDOW")?;
        if !self
            .property(self.root, self.atom(b"_NET_SUPPORTED")?, AtomEnum::ATOM)?
            .value32()
            .is_some_and(|mut atoms| atoms.any(|a| a == move_resize))
        {
            return Err(CuaError::Unsupported(
                "Window manager does not support _NET_MOVERESIZE_WINDOW".into(),
            ));
        }
        self.recheck(&win)?;
        // Gravity 1, all four dimensions supplied, source 1 (application).
        let flags = 1 | (0xf << 8) | (1 << 12);
        let message = ClientMessageEvent::new(
            32,
            win.window,
            move_resize,
            [flags, x as u32, y as u32, w as u32, h as u32],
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
            .map_err(uncertain)?;
        let deadline = Instant::now() + ACTIVATE_TIMEOUT;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(30));
            let live = self.fit_target(app, id).map_err(uncertain)?;
            if contains(self.work_area().map_err(uncertain)?, live.frame) {
                return Ok(live.summary.bounds);
            }
        }
        Err(CuaError::VerificationFailed("fitWindow request sent but window still outside work area; inspect listWindows or ask the user to resize it".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use x11rb::protocol::xproto::{ConfigureWindowAux, CreateWindowAux, PropMode, WindowClass};
    use x11rb::wrapper::ConnectionExt as _;

    #[tokio::test]
    #[ignore = "requires private 1280x720 Xvfb with xfwm4"]
    async fn offscreen_pointer_and_fit_window() {
        let display = std::env::var("CUA_PRIVATE_XVFB").unwrap();
        assert_eq!(display, std::env::var("DISPLAY").unwrap());
        assert!(display.strip_prefix(':').unwrap().parse::<u32>().unwrap() >= 99);
        let connect = || X11::connect(display.clone()).unwrap();
        let host = connect();
        let conn = &host.conn;
        assert!(host.list_x11_windows().unwrap().is_empty());
        let pid = std::process::id();
        let app = pid.to_string();
        let create = |width, height| {
            let win = conn.generate_id().unwrap();
            conn.create_window(
                0,
                win,
                host.root,
                -4,
                17,
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new(),
            )
            .unwrap();
            conn.change_property32(
                PropMode::REPLACE,
                win,
                host.atom(b"_NET_WM_PID").unwrap(),
                AtomEnum::CARDINAL,
                &[pid],
            )
            .unwrap();
            conn.map_window(win).unwrap().check().unwrap();
            format!("{display}/{pid}/0x{win:x}")
        };
        let other = create(220, 180);
        // xfwm4 auto-maximizes oversized windows at map time. Grow it after mapping.
        let id = create(800, 500);
        std::thread::sleep(Duration::from_millis(300));
        let resolve = |id: &str| host.resolve_x11_window(&app, Some(id)).unwrap();
        conn.configure_window(
            resolve(&id).window,
            &ConfigureWindowAux::new()
                .x(-4)
                .y(17)
                .width(1280)
                .height(900),
        )
        .unwrap()
        .check()
        .unwrap();
        std::thread::sleep(Duration::from_millis(120));
        let original = resolve(&id);
        let mut example = original.clone();
        example.summary.bounds.x = -4;
        example.summary.bounds.y = 17;
        let error = host
            .screen_point(&example, (55, 796))
            .unwrap_err()
            .to_string();
        assert!(error.contains("(51,813)"), "{error}");
        assert!(host.screen_point(&example, (3, 0)).is_err());
        assert_eq!(host.screen_point(&example, (4, 0)).unwrap(), (0, 17));
        let untouched = resolve(&other).frame;
        let pointer = || {
            let reply = conn.query_pointer(host.root).unwrap().reply().unwrap();
            (reply.root_x, reply.root_y)
        };
        let before = pointer();
        let outside = (55, 796);
        let inside = (100, 100);
        for action in [
            PointerAction::Buttons(Some(outside), 1, 1),
            PointerAction::Buttons(Some(outside), 5, 1),
            PointerAction::Drag(inside, outside),
            PointerAction::Drag(outside, inside),
        ] {
            let error = connect()
                .pointer(&app, Some(&id), None, action)
                .unwrap_err()
                .to_string();
            for part in ["off screen", "1280x900", "1280x720", "fitWindow"] {
                assert!(error.contains(part), "{error}; {original:?}");
            }
            assert_eq!(pointer(), before);
        }
        assert!(host.fit_window("wrong-app", &id).is_err());
        let backend = super::super::super::LinuxBackend::for_display(&display).unwrap();
        let session = crate::CuaSession::new(std::sync::Arc::new(backend));
        let args = serde_json::json!({"app":app,"window_id":id});
        let result = session
            .dispatch_tool_local("fit_window", &args)
            .await
            .unwrap();
        let live = resolve(&id);
        eprintln!(
            "before {:?}, after {:?}, frame {:?}",
            original.summary.bounds, live.summary.bounds, live.frame
        );
        assert_eq!(
            result.value["bounds"],
            serde_json::json!(live.summary.bounds)
        );
        assert!(contains(host.work_area().unwrap(), live.frame));
        assert_eq!(resolve(&other).frame, untouched);
        assert!(host.visible_point(&live, inside).is_ok());
        conn.change_property8(
            PropMode::REPLACE,
            live.window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"keepassxc\0KeePassXC\0",
        )
        .unwrap()
        .check()
        .unwrap();
        assert!(host.fit_window(&app, &id).is_err());
    }
}
