use super::indexed_element::{require_enabled, resolve, stale};
use crate::contract::{ActionOutcome, CuaError, CuaResult, ElementIdentity, SetValueRequest};
use std::time::Duration;
use tokio::time::timeout;
use zbus::Proxy;

const DEADLINE: Duration = Duration::from_secs(5);
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const TEXT: &str = "org.a11y.atspi.Text";

fn writable(states: &[u32]) -> CuaResult<()> {
    let [low, high, ..] = *states else {
        return Err(stale());
    };
    require_enabled(low)?;
    if low & (1 << 7) == 0 || high & (1 << (43 - 32)) != 0 {
        return Err(CuaError::Unsupported(
            "AX target is read-only or not editable".into(),
        ));
    }
    let visible = (1 << 25) | (1 << 30);
    if low & visible != visible {
        return Err(stale());
    }
    Ok(())
}

async fn prepare<'a>(
    app: &str,
    window: Option<&str>,
    target: &'a ElementIdentity,
    interface: &'static str,
) -> CuaResult<Proxy<'a>> {
    if target.is_password {
        return Err(CuaError::SafetyDenied(
            "cannot verify a password field".into(),
        ));
    }
    let element = resolve(app, window, target).await?;
    writable(&element.states)?;
    let acc = element.proxy("org.a11y.atspi.Accessible").await?;
    let interfaces: Vec<String> = acc.call("GetInterfaces", &()).await.map_err(|_| stale())?;
    if !interfaces.iter().any(|i| i == EDITABLE) {
        return Err(CuaError::Unsupported(
            "AX target does not provide AT-SPI2 EditableText".into(),
        ));
    }
    if !interfaces.iter().any(|i| i == TEXT) {
        return Err(CuaError::Unsupported(
            "AX target does not provide AT-SPI2 Text for verification".into(),
        ));
    }
    element.proxy(interface).await
}

pub(super) async fn write(
    req: &SetValueRequest,
    target: &ElementIdentity,
) -> CuaResult<ActionOutcome> {
    let editable = timeout(
        DEADLINE,
        prepare(&req.app, req.window_id.as_deref(), target, EDITABLE),
    )
    .await
    .map_err(|_| stale())??;
    let uncertain = || {
        CuaError::UncertainDelivery(
            "no set_value acknowledgement; observe before trying again".into(),
        )
    };
    let accepted: bool = timeout(
        DEADLINE,
        editable.call("SetTextContents", &(req.value.as_str(),)),
    )
    .await
    .map_err(|_| uncertain())?
    .map_err(|_| uncertain())?;
    if !accepted {
        return Err(CuaError::VerificationFailed(
            "AT-SPI2 target declined set_value".into(),
        ));
    }
    Ok(ActionOutcome {
        delivered: true,
        summary: format!(
            "set value on element_index {} via AT-SPI2 EditableText",
            target.index
        ),
        note: None,
        snapshot: None,
    })
}

pub(super) async fn read(
    app: &str,
    window: Option<&str>,
    target: &ElementIdentity,
) -> CuaResult<Option<String>> {
    // AT-SPI defines -1 as end of text. Never turn a failed length query into
    // GetText(0, 0), which could falsely verify a request to clear the field.
    let failed = || CuaError::VerificationFailed("cannot read back AT-SPI2 text".into());
    timeout(DEADLINE, async {
        let text = prepare(app, window, target, TEXT).await?;
        text.call("GetText", &(0i32, -1i32))
            .await
            .map(Some)
            .map_err(|_| failed())
    })
    .await
    .map_err(|_| failed())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editable_requires_complete_live_state_and_no_read_only_flag() {
        let low = (1 << 7) | (1 << 8) | (1 << 24) | (1 << 25) | (1 << 30);
        assert!(writable(&[low, 0]).is_ok());
        for bits in [
            low & !(1 << 7),
            low & !(1 << 8),
            low & !(1 << 25),
            low | (1 << 6),
        ] {
            assert!(writable(&[bits, 0]).is_err());
        }
        assert!(writable(&[low, 1 << 11]).is_err());
        assert!(writable(&[low]).is_err());
    }
}
