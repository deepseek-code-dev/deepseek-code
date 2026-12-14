use super::{connect_atspi_bus, resolve_x11_window, walk_atspi_app, Window};
use crate::contract::{
    is_denied_password_manager, CuaError, CuaResult, ElementIdentity, MAX_ALLOWED_TREE_NODES,
};
use zbus::{Connection, Proxy};

pub(super) fn stale() -> CuaError {
    CuaError::StaleElement("AX target changed or unavailable; refresh its tree".into())
}

fn address(id: &str) -> CuaResult<(&str, &str)> {
    // Unique bus names start with ':'. Only the final colon separates the object path.
    let (bus, path) = id.rsplit_once(':').ok_or_else(stale)?;
    zbus::names::UniqueName::try_from(bus).map_err(|_| stale())?;
    zbus::zvariant::ObjectPath::try_from(path).map_err(|_| stale())?;
    Ok((bus, path))
}

pub(super) struct IndexedElement<'a> {
    conn: Connection,
    bus: &'a str,
    path: &'a str,
    pub window: Window,
    pub states: Vec<u32>,
}

impl<'a> IndexedElement<'a> {
    pub async fn proxy(&self, interface: &'static str) -> CuaResult<Proxy<'a>> {
        Proxy::new(&self.conn, self.bus, self.path, interface)
            .await
            .map_err(|_| stale())
    }
}

pub(super) fn require_enabled(state: u32) -> CuaResult<()> {
    if state & (1 << 6) != 0 {
        return Err(stale());
    } // DEFUNCT
    let enabled = (1 << 8) | (1 << 24); // ENABLED and SENSITIVE
    if state & enabled != enabled {
        return Err(CuaError::InvalidArgument("AX target is disabled".into()));
    }
    Ok(())
}

pub(super) async fn resolve<'a>(
    app: &str,
    window_id: Option<&str>,
    target: &'a ElementIdentity,
) -> CuaResult<IndexedElement<'a>> {
    let (bus, path) = address(&target.runtime_id)?;
    let app = app.to_owned();
    let win = tokio::task::spawn_blocking(move || resolve_x11_window(&app))
        .await
        .map_err(|_| stale())??;
    if window_id != Some(&format!("0x{:x}", win.window)) {
        return Err(stale());
    }
    if is_denied_password_manager(&win.wm_class) || is_denied_password_manager(&win.title) {
        return Err(CuaError::SafetyDenied("protected X11 window".into()));
    }
    let conn = connect_atspi_bus().await?;
    // Reuse the observation's window/owner checks. Never resolve a replacement
    // by its ordinal or its coordinates. Stop at the cached row's node budget.
    let limit = target.index.saturating_add(1).min(MAX_ALLOWED_TREE_NODES);
    let (nodes, _) = walk_atspi_app(&conn, &win, limit, limit).await?;
    if !nodes.iter().any(|n| {
        n.runtime_id == target.runtime_id
            && n.role == target.role
            && n.is_password == target.is_password
            && n.identity().name_sha256 == target.name_sha256
    }) {
        return Err(stale());
    }
    let acc = Proxy::new(&conn, bus, path, "org.a11y.atspi.Accessible")
        .await
        .map_err(|_| stale())?;
    let states = acc.call("GetState", &()).await.map_err(|_| stale())?;
    Ok(IndexedElement {
        conn,
        bus,
        path,
        states,
        window: win.window,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unique_sender_and_object_path_round_trip() {
        assert_eq!(
            address(":1.23:/org/a11y/atspi/accessible/5").unwrap(),
            (":1.23", "/org/a11y/atspi/accessible/5")
        );
        for id in ["", "service:/node", ":1.23:invalid", ":1.23:"] {
            assert!(address(id).is_err());
        }
    }
}
