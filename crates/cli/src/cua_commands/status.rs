use deepseek_code_core::computer_use::ipc::{probe_helper, HelperProbe, ProbeError};
use deepseek_code_core::computer_use::GLOBAL_CONTROL;
use serde_json::{json, Value};
use std::path::Path;

pub(super) async fn helper_status(path: &Path) -> Value {
    status_from_probe(path, probe_helper(path).await)
}

pub(super) fn status_from_probe(path: &Path, probe: HelperProbe) -> Value {
    let mut out = json!({"running": probe.ping.is_some(), "socket": path.display().to_string()});
    if let Some(ping) = probe.ping {
        out["ping"] = ping;
        out["diagnostics"] = Value::Null;
    }
    match probe.result {
        Ok(info) => {
            out["compatibility"] = json!(if info.legacy { "legacy" } else { "current" });
            let capabilities = [
                ("element_query", info.element_query),
                (GLOBAL_CONTROL, info.global_control),
            ];
            out["capabilities"] = capabilities
                .into_iter()
                .filter_map(|(name, supported)| supported.then_some(name))
                .collect();
            out["diagnostics"] = json!(info.diagnostics);
        }
        Err(err) => {
            out["compatibility"] = if matches!(err, ProbeError::UnsupportedProtocol(_)) {
                json!("incompatible")
            } else {
                json!("unknown")
            };
            out["reason"] = json!(err.reason());
            out["error"] = json!(err.to_string());
            if err.is_absent() {
                out["hint"] = json!("Run `dcl cua helper install` on macOS to install and start DeepSeek Computer Use.app");
            }
        }
    }
    out
}
