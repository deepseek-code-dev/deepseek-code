use super::{xerr, X11WindowInfo, X11};
use crate::contract::{encode_bgra_to_png, CuaError, CuaResult, ScreenshotPayload};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tokio::time::Instant;
use x11rb::connection::Connection;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt as _, EventMask, ImageFormat,
};

const IDLE_TIMEOUT: Duration = Duration::from_secs(5);

// One dedicated connection per backend. Dropping it releases the redirect and all
// event subscriptions, including on errors. Never share it with grabs or input.
#[derive(Clone, Default)]
pub(crate) struct CaptureCache(Arc<Mutex<Option<Idle<Redirected>>>>);

type Redirected = (X11, X11WindowInfo);

struct Idle<T> {
    value: T,
    expires: Instant,
    // Dropping the slot cancels its timer, including on checkout or reset.
    _timer: JoinSet<()>,
}

impl<T: Send + 'static> Idle<T> {
    fn new(value: T, cache: &Arc<Mutex<Option<Self>>>, expires: Instant) -> Self {
        let cache = Arc::downgrade(cache);
        let mut timer = JoinSet::new();
        timer.spawn(async move {
            tokio::time::sleep_until(expires).await;
            if let Some(cache) = cache.upgrade() {
                let mut slot = cache.lock().await;
                if slot
                    .as_ref()
                    .is_some_and(|old| old.expires <= Instant::now())
                {
                    *slot = None;
                }
            }
        });
        Self {
            value,
            expires,
            _timer: timer,
        }
    }
}

impl CaptureCache {
    pub(crate) async fn clear(&self) {
        *self.0.lock().await = None;
    }

    pub(crate) async fn capture(
        &self,
        display: String,
        win: X11WindowInfo,
    ) -> CuaResult<ScreenshotPayload> {
        let mut slot = self.0.lock().await;
        let cached = slot
            .take()
            .filter(|old| old.expires > Instant::now())
            .map(|old| old.value);
        let (shot, next) = tokio::task::spawn_blocking(move || {
            if win.summary.minimized || (!win.menu && !win.summary.bounds.meets_screenshot_threshold()) {
                return Err(xerr("window is unmapped or too small"));
            }
            let x = match cached.filter(|(x, old)| {
                x.display == display && same_target(old, &win) && x.stable(&win).is_ok()
            }) {
                Some((x, _)) => x,
                None => {
                    let x = X11::connect(display)?;
                    x.redirect(&win)?;
                    // On a non-composited desktop the newly redirected backing store
                    // only contains visible regions until the client handles Expose.
                    std::thread::sleep(Duration::from_millis(120));
                    x.stable(&win)?;
                    x
                }
            };
            let shot = x.read_pixmap(&win)?;
            Ok((shot, (x, win)))
        })
        .await
        .map_err(|e| xerr(format!("capture task failed: {e}")))??;
        *slot = Some(Idle::new(next, &self.0, Instant::now() + IDLE_TIMEOUT));
        Ok(shot)
    }
}

fn same_target(a: &X11WindowInfo, b: &X11WindowInfo) -> bool {
    a.window == b.window
        && a.instance == b.instance
        && a.summary.window_id == b.summary.window_id
        && a.summary.pid == b.summary.pid
        && a.summary.app_name == b.summary.app_name
        && a.summary.title == b.summary.title
        && a.summary.bounds == b.summary.bounds
        && !a.summary.minimized
        && !b.summary.minimized
        && a.frame == b.frame
        && a.ambiguous_geometry == b.ambiguous_geometry
}

impl X11 {
    fn redirect(&self, win: &X11WindowInfo) -> CuaResult<()> {
        let conn = &self.conn;
        conn.composite_query_version(0, 4)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        // A WM may unmap the frame without unmapping its client. Watch the
        // entire path so a same-size remap or XID reuse cannot look warm.
        let attrs = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
        let mut window = win.window;
        for _ in 0..32 {
            conn.change_window_attributes(window, &attrs)
                .map_err(xerr)?
                .check()
                .map_err(xerr)?;
            window = conn
                .query_tree(window)
                .map_err(xerr)?
                .reply()
                .map_err(xerr)?
                .parent;
            if window == self.root {
                return conn
                    .composite_redirect_window(win.window, Redirect::AUTOMATIC)
                    .map_err(xerr)?
                    .check()
                    .map_err(xerr);
            }
        }
        Err(xerr("unexpected X11 window ancestry"))
    }

    fn stable(&self, win: &X11WindowInfo) -> CuaResult<()> {
        let live = self.rechecked_window(win)?;
        if !same_target(&live, win) {
            return Err(CuaError::StaleElement("X11 capture target changed".into()));
        }
        self.check_events()
    }

    fn check_events(&self) -> CuaResult<()> {
        if self.conn.poll_for_event().map_err(xerr)?.is_some() {
            return Err(CuaError::StaleElement(
                "X11 window structure changed during capture".into(),
            ));
        }
        Ok(())
    }

    fn read_pixmap(&self, win: &X11WindowInfo) -> CuaResult<ScreenshotPayload> {
        let bounds = win.summary.bounds;
        let (width, height) = (bounds.width as u16, bounds.height as u16);
        let conn = &self.conn;
        // Never GetImage on a window (it can expose covering windows), and
        // never retain a pixmap ID across frames. Errors drop the connection.
        let pixmap = conn.generate_id().map_err(xerr)?;
        conn.composite_name_window_pixmap(win.window, pixmap)
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        let img = conn
            .get_image(ImageFormat::Z_PIXMAP, pixmap, 0, 0, width, height, u32::MAX)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        conn.free_pixmap(pixmap)
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        self.check_events()?;
        let png_bytes = encode_bgra_to_png(width.into(), height.into(), &img.data)?;
        Ok(ScreenshotPayload {
            png_bytes,
            width: width.into(),
            height: height.into(),
            mime_type: "image/png".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::linux::x11::tests::window;

    #[test]
    fn warm_capture_requires_same_viewable_client_and_geometry() {
        let expected = window(42, ":7/42/0x5");
        let mut live = expected.clone();
        live.summary.focused = !expected.summary.focused;
        assert!(same_target(&expected, &live));
        let changes: &[fn(&mut X11WindowInfo)] = &[
            |w| w.window += 1,
            |w| w.summary.window_id = ":8/42/0x5".into(),
            |w| w.summary.pid += 1,
            |w| w.summary.app_name.clear(),
            |w| w.instance.clear(),
            |w| w.summary.title.clear(),
            |w| w.summary.bounds.width += 1,
            |w| w.frame.height += 1,
            |w| w.summary.minimized = true,
            |w| w.ambiguous_geometry = true,
        ];
        for change in changes {
            let mut changed = expected.clone();
            change(&mut changed);
            assert!(!same_target(&expected, &changed), "{changed:?}");
        }
    }

    #[tokio::test]
    async fn idle_resources_expire_without_another_capture_and_drop_on_reset() {
        let cache = Arc::new(Mutex::new(None));
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        *cache.lock().await = Some(Idle::new(tx, &cache, Instant::now()));
        assert!(tokio::time::timeout(Duration::from_secs(1), rx)
            .await
            .unwrap()
            .is_err());
        assert!(cache.lock().await.is_none());

        let (tx, rx) = tokio::sync::oneshot::channel();
        *cache.lock().await = Some(Idle::new(tx, &cache, Instant::now() + IDLE_TIMEOUT));
        drop(cache);
        assert!(tokio::time::timeout(Duration::from_secs(1), rx)
            .await
            .unwrap()
            .is_err());
    }
}
