//! Type a Vault value into the focused field of one verified X11 window.
//!
//! Many Linux apps expose no accessibility tree, so the window is identified by
//! its X11 ID, process and executable. Where a tree exists, the focused control
//! must also be a password field, or a visible text field when
//! the caller says so.
use super::{ax, LinuxBackend, X11};
use crate::contract::{is_denied_password_manager, CuaError, CuaResult, ElementNode};
use serde::Deserialize;
use std::time::Duration;
use zeroize::Zeroizing;

const MAX_BYTES: usize = 1024;

/// A Vault value, wiped from memory when dropped.
pub type SecretText = Zeroizing<String>;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecureTarget {
    app: String,
    pid: u32,
    window_id: String,
    exe: String,
}

impl SecureTarget {
    pub fn valid(&self) -> bool {
        self.pid > 0
            && self.display().is_some()
            && self.exe.starts_with('/')
            && [&self.app, &self.exe].iter().all(|s| {
                !s.trim().is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control)
            })
            && ![&self.app, &self.exe]
                .into_iter()
                .any(|s| is_denied_password_manager(s))
    }

    /// Window IDs read `:display/pid/0xwindow`; the PID must be the stated one.
    pub fn display(&self) -> Option<&str> {
        let (display, rest) = self.window_id.split_once('/')?;
        let (pid, window) = rest.split_once('/')?;
        (pid.parse() == Ok(self.pid) && window.starts_with("0x")).then_some(display)
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn window_id(&self) -> &str {
        &self.window_id
    }

    fn check_program(&self, client_pid: u32) -> CuaResult<()> {
        let running = std::fs::read_link(format!("/proc/{client_pid}/exe")).ok();
        if client_pid != self.pid || running.as_deref() != Some(std::path::Path::new(&self.exe)) {
            return Err(CuaError::SafetyDenied(
                "the window does not belong to the stated process and executable".into(),
            ));
        }
        Ok(())
    }
}

/// `Some(true)` for a focused password field, `Some(false)` for another focused
/// text field, `None` when the tree does not say.
fn focused_password(nodes: &[ElementNode]) -> Option<bool> {
    let mut focused = nodes.iter().filter(|n| n.focused);
    if focused.clone().any(|n| n.is_password) {
        return Some(true);
    }
    focused.any(|n| n.editable).then_some(false)
}

/// In a window that shows a web page, whether the focused field is not part of
/// it: what is typed into the address bar goes to a search engine.
fn outside_page(nodes: &[ElementNode]) -> bool {
    let is_page = |n: &ElementNode| n.role.starts_with("document");
    let Some(at) = nodes.iter().position(|n| n.focused && n.editable) else {
        return false;
    };
    let mut depth = nodes[at].depth;
    let inside = nodes[..at].iter().rev().any(|n| {
        let ancestor = n.depth < depth;
        depth = depth.min(n.depth);
        ancestor && is_page(n)
    });
    !inside && nodes.iter().any(is_page)
}

/// Called only by the foreground host, outside the JS and MCP dispatch tables.
/// Returns whether the accessibility tree confirmed a password field.
pub async fn fill_secure_field(
    target: SecureTarget,
    resolve: impl FnOnce() -> Option<Zeroizing<String>>,
) -> CuaResult<bool> {
    Ok(fill_secure_field_with_submit(target, false, false, resolve).await? == SecureFill::Filled)
}

#[derive(Debug, PartialEq, Eq)]
pub enum SecureFill {
    Filled,
    UnconfirmedField,
    TargetChanged,
    EnterSent,
    EnterUncertain,
}

/// One host action. Once typing succeeds, never return a retryable fill failure.
/// With `visible` the value goes only into an ordinary text field, such as an
/// account name; without it only into a password field.
pub async fn fill_secure_field_with_submit(
    target: SecureTarget,
    visible: bool,
    submit: bool,
    resolve: impl FnOnce() -> Option<Zeroizing<String>>,
) -> CuaResult<SecureFill> {
    let display = target
        .valid()
        .then(|| target.display())
        .flatten()
        .ok_or_else(|| CuaError::InvalidArgument("invalid Vault fill target".into()))?;
    let backend = LinuxBackend::for_display(display)?;
    let wanted = target.clone();
    let (win, addr) = backend
        .x11(move |x| {
            let find = || x.resolve_x11_window(&wanted.app, Some(&wanted.window_id));
            let win = find()?;
            wanted.check_program(x.client_pid(&win)?)?;
            // Answering the approval prompt may have moved focus to the terminal.
            x.activate(&win)?;
            Ok((find()?, x.atspi_address()))
        })
        .await?;
    let tree = tokio::time::timeout(
        Duration::from_secs(5),
        ax::walk_atspi_app(
            &win,
            addr.as_deref(),
            crate::DEFAULT_MAX_TREE_NODES,
            crate::DEFAULT_MAX_TREE_DEPTH,
        ),
    )
    .await;
    let (nodes, partial) = tree.ok().and_then(Result::ok).unwrap_or_default();
    let verified = focused_password(&nodes);
    if visible && (partial || verified != Some(false) || outside_page(&nodes)) {
        return Err(CuaError::SafetyDenied(
            "visible needs a focused ordinary text field, not a password field or the browser's address bar; nothing filled, Enter not pressed; click the field first".into(),
        ));
    }
    if !visible && verified == Some(false) {
        return Err(CuaError::SafetyDenied(
            "the focused text field is not a password field; nothing filled, Enter not pressed; click the password field first, or pass visible:true if this text field is meant".into(),
        ));
    }
    let mut fields = nodes
        .iter()
        .filter(|n| n.focused && (n.editable || n.is_password));
    let field = fields
        .next()
        .filter(|n| {
            !partial
                && if visible {
                    !n.is_password
                } else {
                    n.role.eq_ignore_ascii_case("password text")
                }
                && n.enabled
                && n.editable
                && fields.next().is_none()
        })
        .map(ElementNode::identity);
    let secret = resolve()
        .filter(|v| (1..=MAX_BYTES).contains(&v.len()))
        .ok_or_else(|| {
            CuaError::SafetyDenied("Vault field unavailable or invalid; check /vault".into())
        })?;
    let (win, target) = backend
        .x11(move |x: &X11| {
            target.check_program(x.client_pid(&win)?)?;
            x.type_secret(&win, &secret)?;
            Ok((win, target))
        })
        .await?;
    if !submit && verified.is_some() {
        return Ok(SecureFill::Filled);
    }
    let Some(field) = field.filter(|_| submit) else {
        return Ok(SecureFill::UnconfirmedField);
    };
    // Rebind by bus, object path, role and window, without reading text.
    let check = async {
        ax::verify_object(&win, addr.as_deref(), &field)
            .await?
            .focused_field(visible)
            .await
    };
    if !matches!(
        tokio::time::timeout(Duration::from_secs(5), check).await,
        Ok(Ok(true))
    ) {
        return Ok(SecureFill::TargetChanged);
    }
    Ok(backend
        .x11(move |x| {
            let sent = x
                .client_pid(&win)
                .and_then(|pid| target.check_program(pid))
                .and_then(|_| x.submit_secret(&win));
            Ok(match sent {
                Ok(()) => SecureFill::EnterSent,
                Err(CuaError::UncertainDelivery(_)) => SecureFill::EnterUncertain,
                Err(_) => SecureFill::TargetChanged,
            })
        })
        .await
        .unwrap_or(SecureFill::EnterUncertain))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn target(key: &str, value: serde_json::Value) -> SecureTarget {
        let mut target = json!({
            "app":"Fixture", "pid":42, "window_id":":77/42/0x1e0000d", "exe":"/opt/fixture/app"
        });
        target[key] = value;
        serde_json::from_value(target).unwrap()
    }

    #[tokio::test]
    async fn invalid_targets_never_reach_the_vault() {
        assert!(target("pid", json!(42)).valid());
        for (key, value) in [
            ("app", json!("1Password")),
            ("app", json!(" ")),
            ("pid", json!(0)),
            ("pid", json!(43)),
            ("window_id", json!("0x1e0000d")),
            ("window_id", json!(":77/42/1")),
            ("exe", json!("app")),
            ("exe", json!("/opt/\napp")),
        ] {
            let bad = target(key, value.clone());
            assert!(!bad.valid(), "{key} {value}");
            assert!(fill_secure_field(bad, || panic!("unexpected resolution"))
                .await
                .is_err());
        }
    }

    #[test]
    fn window_must_belong_to_the_stated_program() {
        let me = std::process::id();
        let exe = std::fs::read_link("/proc/self/exe").unwrap();
        let mut target = target("exe", json!(exe));
        target.pid = me;
        assert!(target.check_program(me).is_ok());
        assert!(target.check_program(me + 1).is_err());
        target.exe = "/usr/bin/other".into();
        assert!(target.check_program(me).is_err());
    }

    #[test]
    fn a_focused_visible_text_field_is_refused() {
        let node = |focused: bool, editable: bool, is_password: bool| -> ElementNode {
            serde_json::from_value(json!({
                "index":0, "depth":0, "role":"text", "runtime_id":"1",
                "frame":{"x":0, "y":0, "width":1, "height":1},
                "focused":focused, "editable":editable, "is_password":is_password
            }))
            .unwrap()
        };
        let password = node(true, true, true);
        let visible = node(true, true, false);
        let idle = node(false, true, true);
        assert_eq!(focused_password(&[idle.clone(), password]), Some(true));
        assert_eq!(focused_password(&[idle.clone(), visible]), Some(false));
        assert_eq!(focused_password(&[idle, node(true, false, false)]), None);
    }

    #[test]
    fn the_address_bar_of_a_browser_is_not_a_page_field() {
        let node = |depth: usize, role: &str, focused: bool| -> ElementNode {
            serde_json::from_value(json!({
                "index":0, "depth":depth, "role":role, "runtime_id":"1",
                "frame":{"x":0, "y":0, "width":1, "height":1},
                "focused":focused, "editable":role == "entry"
            }))
            .unwrap()
        };
        let window = |bar: bool, field: bool| {
            vec![
                node(0, "frame", false),
                node(1, "document web", false),
                node(2, "section", false),
                node(3, "entry", field),
                node(1, "tool bar", false),
                node(2, "entry", bar),
            ]
        };
        assert!(outside_page(&window(true, false)));
        assert!(!outside_page(&window(false, true)));
        assert!(!outside_page(&[node(0, "frame", false), node(1, "entry", true)]));
    }
}
