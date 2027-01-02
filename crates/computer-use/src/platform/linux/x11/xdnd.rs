//! One plain-text Xdnd transfer for Chromium entries without EditableText.
//! XdndSelection is independent of CLIPBOARD and PRIMARY. Never replace another
//! drag, move the pointer, generate keys or offer files, URLs or rich text.
use super::{xerr, CuaError, CuaResult, Duration, Rect, X11WindowInfo, X11};
use crate::platform::linux::ax::{is_blank, same_words, Target};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
    SelectionNotifyEvent, Window, WindowClass, SELECTION_NOTIFY_EVENT, SELECTION_REQUEST_EVENT,
};
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

struct Offer<'a> {
    x: &'a X11,
    target: Window,
    holder: Window,
    leave: u32,
    pending: bool,
}

impl Offer<'_> {
    fn send(&self, kind: u32, data: [u32; 5]) -> CuaResult<()> {
        let msg = ClientMessageEvent::new(32, self.target, kind, data);
        self.x
            .conn
            .send_event(false, self.target, EventMask::NO_EVENT, msg)
            .map_err(xerr)?
            .check()
            .map_err(xerr)
    }
}

impl Drop for Offer<'_> {
    fn drop(&mut self) {
        if self.pending {
            let _ = self.send(self.leave, [self.holder, 0, 0, 0, 0]);
        }
        // Disconnecting the dedicated X11 connection destroys the holder and
        // releases the grab, even if the task was cancelled during negotiation.
    }
}

fn accepts_copy(data: [u32; 5], target: Window, copy: u32) -> bool {
    data[0] == target && data[1] & 1 != 0 && data[4] == copy
}

impl X11 {
    pub(in crate::platform::linux) async fn drop_text(
        &self,
        win: &X11WindowInfo,
        field: &Target,
        bounds: Rect,
        value: &str,
    ) -> CuaResult<()> {
        let conn = &self.conn;
        let target = win.window;
        let version = self
            .property(target, self.atom(b"XdndAware")?, AtomEnum::ATOM)?
            .value32()
            .and_then(|mut v| v.next())
            .unwrap_or(0);
        let window = win.summary.bounds;
        let Some(drop_at) = bounds
            .drop_point(window.width, window.height)
            .filter(|_| version >= 5)
        else {
            return Err(CuaError::Unsupported(
                "requires Xdnd 5 and visible entry bounds".into(),
            ));
        };
        let screen = Rect {
            x: win.summary.bounds.x.saturating_add(bounds.x),
            y: win.summary.bounds.y.saturating_add(bounds.y),
            ..bounds
        };
        let hit = (window.x + drop_at.0, window.y + drop_at.1);
        let selection = self.atom(b"XdndSelection")?;
        let receiver = self.atom(b"_CHROMIUM_DRAG_RECEIVER")?;
        let copy = self.atom(b"XdndActionCopy")?;
        let plain = self.atom(b"text/plain;charset=utf-8")?;
        let enter = self.atom(b"XdndEnter")?;
        let position = self.atom(b"XdndPosition")?;
        let status = self.atom(b"XdndStatus")?;
        let drop = self.atom(b"XdndDrop")?;
        let finished = self.atom(b"XdndFinished")?;
        let holder = conn.generate_id().map_err(xerr)?;
        let mut offer = Offer {
            x: self,
            target,
            holder,
            leave: self.atom(b"XdndLeave")?,
            pending: false,
        };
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
        let owner = || -> CuaResult<Window> {
            Ok(conn
                .get_selection_owner(selection)
                .map_err(xerr)?
                .reply()
                .map_err(xerr)?
                .owner)
        };
        // No awaits with the X server grabbed. Recheck before disclosing text
        // (Chromium may request it during drag-over) and before the sole drop.
        let guard = |expected| -> CuaResult<u32> {
            self.grab_paste_target(win)?;
            if owner()? != expected {
                return Err(CuaError::SafetyDenied(
                    "drag selection occupied or changed".into(),
                ));
            }
            let (x, y) = self.visible_point(win, drop_at)?;
            Ok((u32::from(x as u16) << 16) | u32::from(y as u16))
        };
        let release = || conn.ungrab_server().map_err(xerr)?.check().map_err(xerr);
        field.check_drop_point(screen, hit).await?;
        let point = guard(NONE)?;
        conn.set_selection_owner(holder, selection, CURRENT_TIME)
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        if owner()? != holder {
            return Err(xerr("cannot acquire drag selection"));
        }
        offer.send(enter, [holder, 5 << 24, plain, NONE, NONE])?;
        offer.pending = true;
        let hover = [holder, 0, point, CURRENT_TIME, copy];
        offer.send(position, hover)?;
        release()?;

        let mut ignored = false;
        let deliver = async {
            let mut transferred = false;
            let mut updated = false;
            loop {
                tokio::task::yield_now().await;
                let Some(event) = conn.poll_for_event().map_err(xerr)? else {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    continue;
                };
                match event {
                    Event::SelectionRequest(req)
                        if !transferred
                            && req.response_type == SELECTION_REQUEST_EVENT
                            && req.owner == holder
                            && req.selection == selection
                            && req.target == plain
                            && req.requestor == target
                            && req.property == receiver =>
                    {
                        field.check_drop_point(screen, hit).await?;
                        guard(holder)?;
                        conn.change_property8(
                            PropMode::REPLACE,
                            req.requestor,
                            req.property,
                            plain,
                            value.as_bytes(),
                        )
                        .map_err(xerr)?
                        .check()
                        .map_err(xerr)?;
                        let notify = SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: 0,
                            time: req.time,
                            requestor: req.requestor,
                            selection,
                            target: plain,
                            property: req.property,
                        };
                        conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)
                            .map_err(xerr)?
                            .check()
                            .map_err(xerr)?;
                        transferred = true;
                        release()?;
                    }
                    Event::ClientMessage(msg) if msg.window == holder && msg.format == 32 => {
                        let data = msg.data.as_data32();
                        if msg.type_ == status
                            && offer.pending
                            && transferred
                            && !updated
                            && data == [target, 0, 0, 0, 0]
                        {
                            // Chromium initially reports no action until the renderer
                            // handles drag-over. Update the same position once; this
                            // neither transfers another payload nor issues a drop.
                            updated = true;
                            tokio::time::sleep(Duration::from_millis(150)).await;
                            field.check_drop_point(screen, hit).await?;
                            guard(holder)?;
                            offer.send(position, hover)?;
                            release()?;
                        } else if msg.type_ == status
                            && offer.pending
                            && transferred
                            && accepts_copy(data, target, copy)
                        {
                            field.check_drop_point(screen, hit).await?;
                            guard(holder)?;
                            offer.pending = false;
                            offer.send(drop, [holder, 0, CURRENT_TIME, 0, 0])?;
                            release()?;
                        } else if msg.type_ == finished
                            && !offer.pending
                            && transferred
                            && data[0] == target
                            && data[1] & 1 != 0
                            && data[2] == copy
                        {
                            break;
                        } else {
                            return Err(xerr("entry did not accept a plain-text copy"));
                        }
                    }
                    _ => return Err(xerr("unexpected drag event")),
                }
            }
            // Editors may show the text in steps or split its lines into blocks.
            let shown = tokio::time::Instant::now() + Duration::from_millis(1200);
            loop {
                let actual = field.paste_value().await?;
                if same_words(&actual, value) {
                    self.grab_paste_target(win)?;
                    if owner()? != holder {
                        return Err(xerr("drag selection changed"));
                    }
                    return release();
                }
                if tokio::time::Instant::now() > shown {
                    // Some editors, such as Quill, take a drop and insert nothing.
                    ignored = is_blank(&actual);
                    return Err(xerr(if ignored {
                        "the page ignored the drop"
                    } else {
                        "insert readback mismatch"
                    }));
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        };
        let delivered = deliver.await;
        delivered.map_err(|err| {
            if offer.pending || ignored {
                // The page sees the text only with the drop, which was not sent
                // or left the field empty.
                return CuaError::Unsupported(format!("{err}; nothing was inserted"));
            }
            CuaError::UncertainDelivery(format!(
                "{err}; inspect the entry, do not repeat insertion"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accept_copy_from_selected_window() {
        assert!(accepts_copy([5, 3, 0, 0, 42], 5, 42));
        for msg in [[6, 1, 0, 0, 42], [5, 2, 0, 0, 42], [5, 1, 0, 0, 43]] {
            assert!(!accepts_copy(msg, 5, 42));
        }
    }
}
