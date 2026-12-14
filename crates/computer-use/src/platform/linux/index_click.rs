use super::{connect_atspi_bus, resolve_x11_window, walk_atspi_app, Window};
use crate::contract::{
    is_denied_password_manager, ActionOutcome, ClickRequest, CuaError, CuaResult, ElementIdentity,
    MouseButton,
};
use std::time::Duration;
use x11rb::protocol::xproto::ConnectionExt;
use zbus::Proxy;

const DEADLINE: Duration = Duration::from_secs(5);

fn stale() -> CuaError {
    CuaError::StaleElement("AX target changed or unavailable; refresh its tree".into())
}

fn address(id: &str) -> CuaResult<(&str, &str)> {
    // Unique bus names start with ':'. Only the final colon separates the object path.
    let (bus, path) = id.rsplit_once(':').ok_or_else(stale)?;
    zbus::names::UniqueName::try_from(bus).map_err(|_| stale())?;
    zbus::zvariant::ObjectPath::try_from(path).map_err(|_| stale())?;
    Ok((bus, path))
}

// Do not let a toolkit bring a background window forward to focus its editor.
pub(super) fn owns_keyboard_focus(window: Window) -> Option<bool> {
    let (conn, _) = x11rb::connect(None).ok()?;
    let mut focus = conn.get_input_focus().ok()?.reply().ok()?.focus;
    for _ in 0..32 {
        if focus == window {
            return Some(true);
        }
        if focus <= 1 {
            break;
        }
        let tree = conn.query_tree(focus).ok()?.reply().ok()?;
        if tree.root == focus {
            break;
        }
        focus = tree.parent;
    }
    Some(false)
}

#[derive(Clone, Copy)]
enum Primary {
    Focus,
    Action,
}

fn primary(state: u32) -> CuaResult<Primary> {
    // org.a11y.atspi.StateType: DEFUNCT, EDITABLE, ENABLED, FOCUSABLE, SENSITIVE.
    if state & (1 << 6) != 0 {
        return Err(stale());
    }
    let enabled = (1 << 8) | (1 << 24);
    if state & enabled != enabled {
        return Err(CuaError::InvalidArgument("AX target is disabled".into()));
    }
    if state & (1 << 7) == 0 {
        return Ok(Primary::Action);
    }
    if state & (1 << 11) == 0 {
        return Err(CuaError::Unsupported("editor cannot receive focus".into()));
    }
    Ok(Primary::Focus)
}

async fn prepare<'a>(
    req: &ClickRequest,
    target: &'a ElementIdentity,
) -> CuaResult<(Proxy<'a>, Primary)> {
    let (bus, path) = address(&target.runtime_id)?;
    let app = req.app.clone();
    let win = tokio::task::spawn_blocking(move || resolve_x11_window(&app))
        .await
        .map_err(|_| stale())??;
    if req.window_id.as_deref() != Some(&format!("0x{:x}", win.window)) {
        return Err(stale());
    }
    if is_denied_password_manager(&win.wm_class) || is_denied_password_manager(&win.title) {
        return Err(CuaError::SafetyDenied("protected X11 window".into()));
    }
    let conn = connect_atspi_bus().await?;
    // Reuse the observation's window/owner checks. Never resolve a replacement
    // by its ordinal or its coordinates. Stop at the cached row's node budget.
    let limit = target
        .index
        .saturating_add(1)
        .min(crate::contract::MAX_ALLOWED_TREE_NODES);
    let (nodes, _) = walk_atspi_app(&conn, &win, limit, limit).await?;
    if !nodes.iter().any(|n| {
        n.runtime_id == target.runtime_id
            && n.role == target.role
            && n.identity().name_sha256 == target.name_sha256
    }) {
        return Err(stale());
    }
    let acc = Proxy::new(&conn, bus, path, "org.a11y.atspi.Accessible")
        .await
        .map_err(|_| stale())?;
    let state: Vec<u32> = acc.call("GetState", &()).await.map_err(|_| stale())?;
    let op = primary(*state.first().ok_or_else(stale)?)?;
    let interface = match op {
        Primary::Focus => {
            if tokio::task::spawn_blocking(move || owns_keyboard_focus(win.window))
                .await
                .ok()
                .flatten()
                != Some(true)
            {
                return Err(CuaError::Unsupported(
                    "cannot focus an editor in a background window".into(),
                ));
            }
            "org.a11y.atspi.Component"
        }
        Primary::Action => "org.a11y.atspi.Action",
    };
    let proxy = Proxy::new(&conn, bus, path, interface)
        .await
        .map_err(|_| stale())?;
    if matches!(op, Primary::Action) {
        let name: String = proxy
            .call("GetName", &(0i32,))
            .await
            .map_err(|_| CuaError::Unsupported("no primary click action".into()))?;
        if !matches!(
            name.to_ascii_lowercase().as_str(),
            "click" | "press" | "activate"
        ) {
            return Err(CuaError::Unsupported(
                "default action is not a primary click".into(),
            ));
        }
    }
    Ok((proxy, op))
}

fn receipt(accepted: bool, index: usize) -> CuaResult<ActionOutcome> {
    if !accepted {
        return Err(CuaError::VerificationFailed(
            "AT-SPI2 target declined the indexed click".into(),
        ));
    }
    Ok(ActionOutcome {
        delivered: true,
        summary: format!("AT-SPI2 target accepted click on element_index {index}"),
        note: None,
        snapshot: None,
    })
}

pub(super) async fn dispatch(
    req: &ClickRequest,
    target: &ElementIdentity,
) -> CuaResult<ActionOutcome> {
    if !matches!(req.button, MouseButton::Left) || req.click_count != 1 {
        return Err(CuaError::Unsupported(
            "AT-SPI2 indexed clicks support one primary click".into(),
        ));
    }
    let (proxy, op) = tokio::time::timeout(DEADLINE, prepare(req, target))
        .await
        .map_err(|_| stale())??;
    let send = async {
        match op {
            Primary::Focus => proxy.call("GrabFocus", &()).await,
            Primary::Action => proxy.call("DoAction", &(0i32,)).await,
        }
    };
    let uncertain = || {
        CuaError::UncertainDelivery(
            "no indexed click acknowledgement; observe before trying again".into(),
        )
    };
    let accepted = tokio::time::timeout(DEADLINE, send)
        .await
        .map_err(|_| uncertain())?
        .map_err(|_| uncertain())?;
    receipt(accepted, target.index)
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
    #[test]
    fn focus_is_not_activation_and_refusal_is_not_delivery() {
        let enabled = (1 << 8) | (1 << 24);
        assert!(matches!(primary(enabled), Ok(Primary::Action)));
        assert!(matches!(
            primary(enabled | (1 << 7) | (1 << 11)),
            Ok(Primary::Focus)
        ));
        assert!(primary(enabled | (1 << 7)).is_err());
        assert!(primary(enabled | (1 << 6)).is_err());
        assert!(primary(0).is_err());
        assert!(receipt(true, 3).unwrap().delivered);
        assert!(receipt(false, 3).is_err());
    }
}
