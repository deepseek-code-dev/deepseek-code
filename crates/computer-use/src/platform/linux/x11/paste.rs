//! One directed paste for AT-SPI text entries that lack EditableText.
//! The dedicated connection owns the temporary window and any short server
//! grab. Dropping it on error never clears a subsequent clipboard owner.
use super::{xerr, CuaError, CuaResult, Duration, X11WindowInfo, X11};
use crate::platform::linux::ax::Target;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, KeyButMask, KeyPressEvent, PropMode,
    SelectionNotifyEvent, Window, WindowClass, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
    SELECTION_NOTIFY_EVENT, SELECTION_REQUEST_EVENT,
};
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

#[derive(Default)]
struct Conversion {
    requestor: Option<Window>,
    reads: u8,
}

impl Conversion {
    fn accept(&mut self, window: Window, text: bool) -> CuaResult<()> {
        // Chromium reads the payload for the paste event and again for insertion.
        // These are conversions of ONE shortcut, not a reason to send another.
        if *self.requestor.get_or_insert(window) != window || (text && self.reads >= 2) {
            return Err(CuaError::SafetyDenied(
                "unexpected clipboard conversion".into(),
            ));
        }
        self.reads += u8::from(text);
        Ok(())
    }
}

impl X11 {
    pub(super) fn grab_paste_target(&self, win: &X11WindowInfo) -> CuaResult<()> {
        self.grab_focused(win)?;
        if self.client_pid(win)? != win.summary.pid
            || self
                .conn
                .get_input_focus()
                .map_err(xerr)?
                .reply()
                .map_err(xerr)?
                .focus
                != win.window
        {
            return Err(CuaError::SafetyDenied(
                "paste window owner or focus changed".into(),
            ));
        }
        Ok(())
    }

    pub(in crate::platform::linux) async fn paste(
        &self,
        win: &X11WindowInfo,
        field: &Target,
        value: &str,
    ) -> CuaResult<()> {
        let conn = &self.conn;
        let selection = self.atom(b"CLIPBOARD")?;
        let targets = self.atom(b"TARGETS")?;
        let utf8 = self.atom(b"UTF8_STRING")?;
        let plain = self.atom(b"text/plain;charset=utf-8")?;
        let owner = || -> CuaResult<Window> {
            Ok(conn
                .get_selection_owner(selection)
                .map_err(xerr)?
                .reply()
                .map_err(xerr)?
                .owner)
        };
        let Some((key, false)) = self.keymap()?.stroke(b'v'.into()) else {
            return Err(CuaError::Unsupported("no unshifted v key".into()));
        };
        let holder = conn.generate_id().map_err(xerr)?;
        conn.create_window(
            0,
            holder,
            self.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )
        .map_err(xerr)?
        .check()
        .map_err(xerr)?;
        if !field.paste_value().await?.is_empty() {
            return Err(CuaError::SafetyDenied(
                "paste requires an empty entry".into(),
            ));
        }
        self.grab_paste_target(win)?;
        if owner()? != NONE {
            return Err(CuaError::SafetyDenied("clipboard occupied".into()));
        }
        conn.set_selection_owner(holder, selection, CURRENT_TIME)
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        if owner()? != holder {
            return Err(xerr("cannot acquire clipboard"));
        }
        let deliver = async {
            for response_type in [KEY_PRESS_EVENT, KEY_RELEASE_EVENT] {
                let event = KeyPressEvent {
                    response_type,
                    detail: key,
                    sequence: 0,
                    time: CURRENT_TIME,
                    root: self.root,
                    event: win.window,
                    child: NONE,
                    root_x: 0,
                    root_y: 0,
                    event_x: 0,
                    event_y: 0,
                    state: KeyButMask::CONTROL,
                    same_screen: true,
                };
                conn.send_event(false, win.window, EventMask::NO_EVENT, event)
                    .map_err(xerr)?
                    .check()
                    .map_err(xerr)?;
            }
            conn.ungrab_server().map_err(xerr)?.check().map_err(xerr)?;

            let mut conversion = Conversion::default();
            loop {
                // Yield even under a stream of requests so cancellation and the
                // outer deadline bound the entire transaction, including AX reads.
                tokio::task::yield_now().await;
                let Some(event) = conn.poll_for_event().map_err(xerr)? else {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    if conversion.reads > 0 {
                        let actual = field.paste_value().await?;
                        if actual == value {
                            self.grab_paste_target(win)?;
                            if owner()? != holder {
                                return Err(xerr("clipboard ownership changed"));
                            }
                            conn.destroy_window(holder)
                                .map_err(xerr)?
                                .check()
                                .map_err(xerr)?;
                            return conn.ungrab_server().map_err(xerr)?.check().map_err(xerr);
                        }
                        if !actual.is_empty() {
                            return Err(xerr("paste readback mismatch"));
                        }
                    }
                    continue;
                };
                let Event::SelectionRequest(req) = event else {
                    return Err(xerr("unexpected event during paste"));
                };
                if req.response_type != SELECTION_REQUEST_EVENT
                    || req.owner != holder
                    || req.selection != selection
                    || req.property == NONE
                {
                    return Err(xerr("invalid clipboard request"));
                }
                // VNC servers and clipboard managers may probe TARGETS. Never
                // provide them even the target list, much less the payload.
                if req.target == targets
                    && self.resource_pid(req.requestor).ok() != Some(win.summary.pid)
                {
                    continue;
                }
                let text = req.target == utf8 || req.target == plain;
                conversion.accept(req.requestor, text)?;
                if text && !field.paste_value().await?.is_empty() {
                    return Err(xerr("entry changed during paste"));
                }
                // No AX calls or waits for other clients while the server is grabbed.
                self.grab_paste_target(win)?;
                if owner()? != holder || self.resource_pid(req.requestor)? != win.summary.pid {
                    return Err(xerr("clipboard owner or requesting process changed"));
                }
                let property = if text {
                    conn.change_property8(
                        PropMode::REPLACE,
                        req.requestor,
                        req.property,
                        req.target,
                        value.as_bytes(),
                    )
                    .map_err(xerr)?
                    .check()
                    .map_err(xerr)?;
                    req.property
                } else if req.target == targets {
                    conn.change_property32(
                        PropMode::REPLACE,
                        req.requestor,
                        req.property,
                        AtomEnum::ATOM,
                        &[targets, utf8, plain],
                    )
                    .map_err(xerr)?
                    .check()
                    .map_err(xerr)?;
                    req.property
                } else {
                    NONE
                };
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: req.requestor,
                    selection,
                    target: req.target,
                    property,
                };
                conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)
                    .map_err(xerr)?
                    .check()
                    .map_err(xerr)?;
                conn.ungrab_server().map_err(xerr)?.check().map_err(xerr)?;
            }
        };
        deliver.await.map_err(|err| {
            CuaError::UncertainDelivery(format!(
                "{err}; inspect the entry, do not repeat the paste"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_shortcut_allows_two_reads_only_from_the_same_requestor() {
        let mut conversion = Conversion::default();
        conversion.accept(42, false).unwrap();
        conversion.accept(42, true).unwrap();
        assert!(conversion.accept(43, false).is_err());
        assert!(conversion.accept(43, true).is_err());
        conversion.accept(42, false).unwrap();
        conversion.accept(42, true).unwrap();
        conversion.accept(42, false).unwrap();
        assert!(conversion.accept(42, true).is_err());
    }
}
