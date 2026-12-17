//! Unlike an ordinary set_value, never launch, retarget, change focus or read back.
use super::*;
use crate::contract::is_denied_password_manager;
use core_foundation::base::CFType;
use serde::{Deserialize, Serialize};

extern "C" {
    fn dc_copy_pinned_identifier(pid: i32, cdhash: CFStringRef) -> CFStringRef;
    fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut i32) -> AXError;
    fn AXUIElementGetTypeID() -> usize;
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecureTarget {
    app: String,
    pid: i32,
    window_id: String,
    identifier: String,
    cdhash: String,
}

fn element_attr(elem: AXUIElementRef, key: &str) -> Option<CFType> {
    let mut raw = std::ptr::null();
    let key = CFString::new(key);
    unsafe {
        if AXUIElementCopyAttributeValue(elem, key.as_concrete_TypeRef(), &mut raw) != 0
            || raw.is_null()
        {
            return None;
        }
        let value = CFType::wrap_under_create_rule(raw);
        (CFGetTypeID(raw) == AXUIElementGetTypeID()).then_some(value)
    }
}

impl SecureTarget {
    pub fn valid(&self) -> bool {
        self.pid > 0
            && self.window_id.parse::<u32>().is_ok_and(|w| w > 0)
            && self.cdhash.len() == 40
            && self
                .cdhash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && [&self.app, &self.identifier]
                .iter()
                .all(|s| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            && !is_denied_password_manager(&self.app)
    }

    fn matches_field(
        &self,
        role: &str,
        subrole: &str,
        identifier: &str,
        enabled: bool,
        focused: bool,
        writable: bool,
    ) -> bool {
        role == "AXTextField"
            && subrole == "AXSecureTextField"
            && identifier == self.identifier
            && enabled
            && focused
            && writable
    }

    pub(crate) fn focused_field(&self) -> Option<CFType> {
        if !self.valid()
            || require_ax_permission().is_err()
            || macos_screen_lock_state() != Some(false)
        {
            return None;
        }
        let wid = self.window_id.parse().ok()?;
        let window = enumerate_mac_windows()
            .into_iter()
            .find(|w| w.pid == self.pid as u32 && w.window_id == wid && w.app_name == self.app)?;
        if is_denied_password_manager(&window.title) {
            return None;
        }
        let hash = CFString::new(&self.cdhash);
        let id = unsafe { dc_copy_pinned_identifier(self.pid, hash.as_concrete_TypeRef()) };
        if id.is_null() {
            return None;
        }
        let id = unsafe { CFString::wrap_under_create_rule(id) };
        if is_denied_password_manager(&id.to_string()) {
            return None;
        }
        let app = unsafe { AXUIElementCreateApplication(self.pid) };
        if app.is_null() {
            return None;
        }
        let _app = unsafe { CFType::wrap_under_create_rule(app) };
        let field = element_attr(app, "AXFocusedUIElement")?;
        let elem = field.as_CFTypeRef();
        let mut pid = 0;
        let mut writable = false;
        let attr = CFString::new("AXValue");
        if unsafe { AXUIElementGetPid(elem, &mut pid) } != 0
            || pid != self.pid
            || ax_copy_bool(app, "AXFrontmost") != Some(true)
            || ax_window_id(element_attr(elem, "AXWindow")?.as_CFTypeRef()) != Some(wid)
            || unsafe {
                AXUIElementIsAttributeSettable(elem, attr.as_concrete_TypeRef(), &mut writable)
            } != 0
            || !self.matches_field(
                &ax_copy_string(elem, "AXRole")?,
                &ax_copy_string(elem, "AXSubrole")?,
                &ax_copy_string(elem, "AXIdentifier")?,
                ax_copy_bool(elem, "AXEnabled")?,
                ax_copy_bool(elem, "AXFocused")?,
                writable,
            )
        {
            return None;
        }
        // A browser process signature cannot establish the origin of a web form.
        let mut parent = element_attr(elem, "AXParent")?;
        for _ in 0..32 {
            let raw = parent.as_CFTypeRef();
            match ax_copy_string(raw, "AXRole")?.as_str() {
                "AXWebArea" => return None,
                "AXWindow" => return (ax_window_id(raw) == Some(wid)).then_some(field),
                _ => parent = element_attr(raw, "AXParent")?,
            }
        }
        None
    }

    pub(crate) fn write_once(&self, expected: &CFType, value: &str) -> bool {
        let Some(field) = self.focused_field() else {
            return false;
        };
        let elem = expected.as_CFTypeRef();
        if unsafe { CFEqual(elem, field.as_CFTypeRef()) } == 0 {
            return false;
        }
        let attr = CFString::new("AXValue");
        let value = CFString::new(value);
        unsafe {
            AXUIElementSetAttributeValue(elem, attr.as_concrete_TypeRef(), value.as_CFTypeRef())
                == 0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_named_focused_writable_secure_control_matches() {
        let target = SecureTarget {
            app: "Fixture".into(),
            pid: 42,
            window_id: "2".into(),
            identifier: "login".into(),
            cdhash: "a".repeat(40),
        };
        let role = "AXTextField";
        let secure = "AXSecureTextField";
        assert!(target.matches_field(role, secure, "login", true, true, true));
        assert!(!target.matches_field("AXGroup", secure, "login", true, true, true));
        assert!(!target.matches_field(role, "", "login", true, true, true));
        assert!(!target.matches_field(role, secure, "other", true, true, true));
        assert!(!target.matches_field(role, secure, "login", false, true, true));
        assert!(!target.matches_field(role, secure, "login", true, false, true));
        assert!(!target.matches_field(role, secure, "login", true, true, false));
    }
}
