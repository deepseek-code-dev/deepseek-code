use super::{CuaError, CuaResult, OwnedObjectPath, Window};
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt};
use zbus::{fdo::DBusProxy, names::OwnedUniqueName};

// _NET_WM_PID is client supplied. Only use it to bind an AX tree when the
// local X server independently identifies the same owner for this XID.
pub(super) fn verify_window_owner(window: Window, pid: u32) -> CuaResult<()> {
    let unavailable = || CuaError::Platform("cannot verify the local X11 window owner".into());
    let (conn, _) = x11rb::connect(None).map_err(|_| unavailable())?;
    let spec = ClientIdSpec {
        client: window,
        mask: ClientIdMask::LOCAL_CLIENT_PID,
    };
    let reply = conn
        .res_query_client_ids(&[spec])
        .map_err(|_| unavailable())?
        .reply()
        .map_err(|_| unavailable())?;
    if !matches!(&reply.ids[..], [id] if pid != 0 && id.spec.mask == spec.mask && id.value == [pid])
    {
        return Err(unavailable());
    }
    Ok(())
}

pub(super) async fn resolve_root(
    conn: &zbus::Connection,
    registry: &zbus::Proxy<'_>,
    pid: u32,
) -> CuaResult<(String, OwnedObjectPath)> {
    let unavailable = || CuaError::Platform("cannot resolve AT-SPI2 application owners".into());
    let roots: Vec<(OwnedUniqueName, OwnedObjectPath)> = registry
        .call("GetChildren", &())
        .await
        .map_err(|_| unavailable())?;
    let dbus = DBusProxy::new(conn).await.map_err(|_| unavailable())?;
    let mut matched = None;
    for (bus, path) in roots {
        match dbus.get_connection_unix_process_id((&bus).into()).await {
            Ok(owner) if owner == pid => {
                if matched.is_some() {
                    return Err(CuaError::InvalidArgument(
                        "ambiguous AT-SPI2 roots for window owner".into(),
                    ));
                }
                matched = Some((bus.to_string(), path));
            }
            Ok(_) | Err(zbus::fdo::Error::NameHasNoOwner(_)) => (),
            Err(_) => return Err(unavailable()),
        }
    }
    matched.ok_or_else(|| CuaError::NotFound("no AT-SPI2 root for window owner".into()))
}

#[cfg(test)]
mod tests {
    use super::super::{select_x11_window, Rect, X11WindowInfo};

    fn window(pid: u32, class: &str) -> X11WindowInfo {
        X11WindowInfo {
            window: pid,
            pid,
            wm_class: class.into(),
            title: String::new(),
            bounds: Rect::default(),
        }
    }

    #[test]
    fn numeric_selector_uses_only_nonzero_pid() {
        assert_eq!(
            select_x11_window(vec![window(12, "13"), window(13, "target")], "13")
                .unwrap()
                .pid,
            13
        );
        assert!(select_x11_window(vec![window(12, "13")], "13").is_err());
        assert!(select_x11_window(vec![window(0, "unknown")], "0").is_err());
    }

    #[test]
    fn ambiguous_app_or_pid_never_picks_the_first_window() {
        assert!(select_x11_window(vec![window(12, "same"), window(13, "same")], "same").is_err());
        assert!(select_x11_window(vec![window(12, "first"), window(12, "second")], "12").is_err());
    }
}
