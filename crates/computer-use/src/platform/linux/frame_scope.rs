//! Identify the one AX frame belonging to an already verified X11 window.
use super::{
    index_click::owns_keyboard_focus, resolve_x11_window, CuaError, CuaResult, OwnedObjectPath,
    Rect, X11WindowInfo,
};
use zbus::{
    proxy::{Builder, CacheProperties},
    Connection, Proxy,
};

const FRAME: u32 = 23; // org.a11y.atspi.Role.FRAME
const ACTIVE: u32 = 1 << 1;
const DEFUNCT: u32 = 1 << 6;
const ON_SCREEN: u32 = (1 << 25) | (1 << 30); // SHOWING and VISIBLE
const MAX_FRAMES: i32 = 32;

fn ambiguous() -> CuaError {
    CuaError::InvalidArgument("ambiguous AT-SPI2 application windows".into())
}

async fn accessible<'a>(
    conn: &Connection,
    bus: &'a str,
    path: &'a OwnedObjectPath,
) -> zbus::Result<Proxy<'a>> {
    Builder::new(conn)
        .destination(bus)?
        .path(path.as_str())?
        .interface("org.a11y.atspi.Accessible")?
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

fn visible(state: u32) -> CuaResult<bool> {
    let shown = state & ON_SCREEN == ON_SCREEN;
    if state & DEFUNCT != 0 || (!shown && state & ACTIVE != 0) {
        return Err(ambiguous());
    }
    Ok(shown)
}

// An active frame elsewhere or another showing frame at the same bounds makes
// focus alone insufficient. Do not look at either frame's descendants to decide.
fn candidate(state: u32, bounds: Rect, win: &X11WindowInfo) -> CuaResult<bool> {
    let active = state & ACTIVE != 0;
    if active != (bounds == win.bounds) {
        return Err(ambiguous());
    }
    Ok(active)
}

pub(super) async fn resolve(
    conn: &Connection,
    bus: &str,
    root: &OwnedObjectPath,
    win: &X11WindowInfo,
) -> CuaResult<OwnedObjectPath> {
    let app = accessible(conn, bus, root).await.map_err(|_| ambiguous())?;
    let count: i32 = app
        .get_property("ChildCount")
        .await
        .map_err(|_| ambiguous())?;
    if !(2..=MAX_FRAMES).contains(&count) || win.title.trim().is_empty() {
        return Err(ambiguous());
    }
    let mut selected = None;
    for i in 0..count {
        let (sender, path): (String, OwnedObjectPath) = app
            .call("GetChildAtIndex", &(i,))
            .await
            .map_err(|_| ambiguous())?;
        if sender != bus {
            return Err(ambiguous());
        }
        let frame = accessible(conn, bus, &path)
            .await
            .map_err(|_| ambiguous())?;
        let role: u32 = frame.call("GetRole", &()).await.map_err(|_| ambiguous())?;
        if role != FRAME {
            return Err(ambiguous());
        }
        let states: Vec<u32> = frame.call("GetState", &()).await.map_err(|_| ambiguous())?;
        let state = *states.first().ok_or_else(ambiguous)?;
        if !visible(state)? {
            continue;
        }
        let component = Proxy::new(conn, bus, path.as_str(), "org.a11y.atspi.Component")
            .await
            .map_err(|_| ambiguous())?;
        let (x, y, width, height) = component
            .call("GetExtents", &(0u32,))
            .await
            .map_err(|_| ambiguous())?;
        if candidate(
            state,
            Rect {
                x,
                y,
                width,
                height,
            },
            win,
        )? {
            let name: String = frame.get_property("Name").await.map_err(|_| ambiguous())?;
            if selected.is_some() || name != win.title {
                return Err(ambiguous());
            }
            selected = Some(path.clone());
        }
    }
    let frame = selected.ok_or_else(ambiguous)?;
    let expected = win.clone();
    tokio::task::spawn_blocking(move || {
        let current = resolve_x11_window(&expected.pid.to_string())?;
        if current.window != expected.window
            || current.bounds != expected.bounds
            || current.title != expected.title
            || current.wm_class != expected.wm_class
            || owns_keyboard_focus(current.window) != Some(true)
        {
            return Err(ambiguous());
        }
        super::ax_target::verify_window_owner(current.window, current.pid)
    })
    .await
    .map_err(|_| ambiguous())??;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_inactive_frames_can_be_skipped_but_not_defunct_or_hidden_active() {
        assert!(!visible(0).unwrap());
        assert!(!visible(1 << 30).unwrap());
        assert!(visible(ON_SCREEN | ACTIVE).unwrap());
        assert!(visible(ACTIVE).is_err());
        assert!(visible(ON_SCREEN | DEFUNCT).is_err());
    }
    #[test]
    fn same_size_is_not_identity_and_overlapping_showing_frames_are_ambiguous() {
        let bounds = Rect {
            x: 120,
            y: 60,
            width: 350,
            height: 200,
        };
        let win = X11WindowInfo {
            window: 1,
            pid: 2,
            title: "Current".into(),
            wm_class: "Fixture".into(),
            bounds,
        };
        let elsewhere = Rect { x: 0, ..bounds };
        assert!(candidate(ON_SCREEN | ACTIVE, bounds, &win).unwrap());
        assert!(!candidate(ON_SCREEN, elsewhere, &win).unwrap());
        assert!(candidate(ON_SCREEN, bounds, &win).is_err());
        assert!(candidate(ON_SCREEN | ACTIVE, elsewhere, &win).is_err());
    }
}
