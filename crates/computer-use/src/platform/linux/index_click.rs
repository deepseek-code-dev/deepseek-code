use super::{
    indexed_element::{require_enabled, resolve, stale},
    Window,
};
use crate::contract::{
    ActionOutcome, ClickRequest, CuaError, CuaResult, ElementIdentity, MouseButton,
};
use std::time::Duration;
use x11rb::protocol::xproto::ConnectionExt;
use zbus::Proxy;

const DEADLINE: Duration = Duration::from_secs(5);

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
    require_enabled(state)?;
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
    let element = resolve(&req.app, req.window_id.as_deref(), target).await?;
    let op = primary(*element.states.first().ok_or_else(stale)?)?;
    let interface = match op {
        Primary::Focus => {
            let window = element.window;
            if tokio::task::spawn_blocking(move || owns_keyboard_focus(window))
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
    let proxy = element.proxy(interface).await?;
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
