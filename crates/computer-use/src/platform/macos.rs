//! Pure Rust macOS Computer Use backend using CoreGraphics, CoreFoundation,
//! ApplicationServices (AXUIElement), and non-preemptive CGEvent::post_to_pid.

use crate::contract::{
    encode_bgra_to_png, parse_key_chord, render_ax_tree, validate_png_dimensions, ActionOutcome,
    AppSnapshot, AppSummary, ClickRequest, CuaError, CuaResult, DesktopCloseOutcome, DesktopInfo,
    DragRequest, ElementIdentity, ElementNode, GlobalAction, KeyChord, LaunchedProcess, MouseButton, ObserveRequest,
    PlatformBackend, PressKeyRequest, Rect, ScreenshotPayload, ScrollDirection, ScrollRequest,
    SecondaryActionRequest, SetValueRequest, StructuredSnapshot, TypeTextRequest, WindowSummary,
};
use async_trait::async_trait;
use core_foundation::array::{CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef};
use core_foundation::base::{CFEqual, CFGetTypeID, CFHash, CFRelease, CFRetain, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionaryGetValue, CFDictionaryRef};
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::display::{
    CGPoint, CGRect, CGSize, CGWindowListCopyWindowInfo, CGWindowListCreateImage,
};
use core_graphics::image::CGImage;
use core_graphics::window::{
    kCGNullWindowID, kCGWindowImageBoundsIgnoreFraming, kCGWindowListExcludeDesktopElements,
    kCGWindowListOptionIncludingWindow, kCGWindowListOptionOnScreenOnly,
};
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventType, CGMouseButton, EventField, ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use foreign_types_shared::ForeignType;
use std::collections::HashMap;
use std::ffi::c_void;

mod global;
mod page;
pub(crate) mod secure;

type AXUIElementRef = *const c_void;
type AXError = i32;

const K_AX_ERROR_SUCCESS: AXError = 0;
const K_AX_ERROR_CANNOT_COMPLETE: AXError = -25204;
const K_AX_ERROR_ATTRIBUTE_UNSUPPORTED: AXError = -25205;
const K_AX_VALUE_CGPOINT_TYPE: i32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: i32 = 2;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementCopyActionNames(element: AXUIElementRef, names: *mut CFArrayRef) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXUIElementIsAttributeSettable(
        element: AXUIElementRef,
        attribute: CFStringRef,
        settable: *mut bool,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    fn AXValueGetValue(value: CFTypeRef, value_type: i32, value_ptr: *mut c_void) -> bool;
    fn _AXUIElementGetWindow(element: AXUIElementRef, out: *mut u32) -> AXError;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGEventSetWindowLocation(event: core_graphics::sys::CGEventRef, point: CGPoint);
    #[cfg(test)]
    fn CGEventGetWindowLocation(event: core_graphics::sys::CGEventRef) -> CGPoint;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionCreateWithName(
        assertion_type: CFStringRef,
        assertion_level: u32,
        assertion_name: CFStringRef,
        assertion_id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(assertion_id: u32) -> i32;
}

struct DisplayAwakeGuard {
    assertion_id: Option<u32>,
}

impl DisplayAwakeGuard {
    fn hold() -> Self {
        let ty = CFString::new("PreventUserIdleDisplaySleep");
        let name = CFString::new("DeepSeek Code Computer Use");
        let mut id: u32 = 0;
        let rc = unsafe {
            IOPMAssertionCreateWithName(
                ty.as_concrete_TypeRef(),
                255, // kIOPMAssertionLevelOn
                name.as_concrete_TypeRef(),
                &mut id,
            )
        };
        Self {
            assertion_id: (rc == 0 && id != 0).then_some(id),
        }
    }
}

impl Drop for DisplayAwakeGuard {
    fn drop(&mut self) {
        if let Some(id) = self.assertion_id.take() {
            unsafe {
                IOPMAssertionRelease(id);
            }
        }
    }
}

extern "C" {
    fn dc_virtual_display_is_supported() -> i32;
    fn dc_virtual_display_create(
        name: *const std::os::raw::c_char,
        width: u32,
        height: u32,
        refresh_rate: f64,
        handle_out: *mut *mut c_void,
    ) -> u32;
    fn dc_virtual_display_destroy(handle: *mut c_void);
}

struct MacVirtualDisplay {
    name: String,
    display_id: u32,
    handle: usize,
    launched_pids: Vec<u32>,
}

impl Drop for MacVirtualDisplay {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe {
                dc_virtual_display_destroy(self.handle as *mut c_void);
            }
            self.handle = 0;
        }
    }
}

pub struct MacOsBackend {
    virtual_display: tokio::sync::Mutex<Option<MacVirtualDisplay>>,
}

impl MacOsBackend {
    pub fn new() -> Self {
        Self {
            virtual_display: tokio::sync::Mutex::new(None),
        }
    }
}

impl Default for MacOsBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
struct MacWindow {
    window_id: u32,
    pid: u32,
    app_name: String,
    title: String,
    bounds: Rect,
    layer: i64,
}

// Direct PID delivery skips WindowServer's hit test. AppKit reads the window
// number from Quartz field 51 and the point relative to its top-left corner.
const WINDOW_NUMBER: u32 = 51;

impl MacWindow {
    fn target_pointer(&self, event: &CGEvent) {
        let point = event.location();
        let local = CGPoint::new(
            point.x - self.bounds.x as f64,
            point.y - self.bounds.y as f64,
        );
        event.set_integer_value_field(WINDOW_NUMBER, i64::from(self.window_id));
        unsafe { CGEventSetWindowLocation(event.as_ptr(), local) };
    }
}

fn is_macos_screen_locked() -> bool {
    macos_screen_lock_state().unwrap_or(false)
}

fn macos_screen_lock_state() -> Option<bool> {
    let dict = unsafe { CGSessionCopyCurrentDictionary() };
    if dict.is_null() {
        return None;
    }
    let key = CFString::new("CGSSessionScreenIsLocked");
    let val = unsafe { CFDictionaryGetValue(dict, key.as_concrete_TypeRef() as *const c_void) };
    let locked = if val.is_null() {
        Some(false) // The lock key is normally absent when unlocked.
    } else if unsafe { CFGetTypeID(val) == CFBoolean::type_id() } {
        let b = unsafe { CFBoolean::wrap_under_get_rule(val as _) };
        Some(bool::from(b))
    } else {
        None
    };
    unsafe { CFRelease(dict as CFTypeRef) };
    locked
}

fn require_ax_permission() -> CuaResult<()> {
    if unsafe { AXIsProcessTrusted() } {
        Ok(())
    } else {
        Err(CuaError::PermissionDenied(
            "macOS Accessibility permission not granted. Run 'dcl cua setup' in a local macOS terminal (or enable Accessibility in System Settings -> Privacy & Security -> Accessibility)".into(),
        ))
    }
}

fn dict_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
    let k = CFString::new(key);
    let val = unsafe { CFDictionaryGetValue(dict, k.as_concrete_TypeRef() as *const c_void) };
    if val.is_null() {
        return None;
    }
    let s = unsafe { CFString::wrap_under_get_rule(val as CFStringRef) };
    Some(s.to_string())
}

fn dict_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
    let k = CFString::new(key);
    let val = unsafe { CFDictionaryGetValue(dict, k.as_concrete_TypeRef() as *const c_void) };
    if val.is_null() {
        return None;
    }
    let num = unsafe { CFNumber::wrap_under_get_rule(val as _) };
    num.to_i64()
}

fn dict_f64(dict: CFDictionaryRef, key: &str) -> Option<f64> {
    let k = CFString::new(key);
    let val = unsafe { CFDictionaryGetValue(dict, k.as_concrete_TypeRef() as *const c_void) };
    if val.is_null() {
        return None;
    }
    unsafe { CFNumber::wrap_under_get_rule(val as _) }.to_f64()
}

fn dict_bounds(dict: CFDictionaryRef) -> Rect {
    let k = CFString::new("kCGWindowBounds");
    let val = unsafe { CFDictionaryGetValue(dict, k.as_concrete_TypeRef() as *const c_void) };
    if val.is_null() {
        return Rect::default();
    }
    let b = val as CFDictionaryRef;
    Rect {
        x: dict_i64(b, "X").unwrap_or(0) as i32,
        y: dict_i64(b, "Y").unwrap_or(0) as i32,
        width: dict_i64(b, "Width").unwrap_or(0) as i32,
        height: dict_i64(b, "Height").unwrap_or(0) as i32,
    }
}

/// Normal windows first, then system dialogs and panels, so a name still
/// resolves to an application's main window when it has one.
fn enumerate_mac_windows() -> Vec<MacWindow> {
    let mut windows = mac_windows_front_to_back();
    windows.sort_by_key(|w| w.layer != 0);
    windows
}

fn mac_windows_front_to_back() -> Vec<MacWindow> {
    let mut out = Vec::new();
    let opts = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    let list_ref = unsafe { CGWindowListCopyWindowInfo(opts, kCGNullWindowID) };
    if list_ref.is_null() {
        return out;
    }
    let count = unsafe { CFArrayGetCount(list_ref) };
    for i in 0..count {
        let dict = unsafe { CFArrayGetValueAtIndex(list_ref, i) as CFDictionaryRef };
        if dict.is_null() {
            continue;
        }
        let layer = dict_i64(dict, "kCGWindowLayer").unwrap_or(-1);
        let app_name = dict_string(dict, "kCGWindowOwnerName").unwrap_or_default();
        // The Dock and WindowServer own invisible full-screen layers.
        if layer < 0 || (layer != 0 && matches!(app_name.as_str(), "Dock" | "Window Server")) {
            continue;
        }
        if dict_f64(dict, "kCGWindowAlpha") == Some(0.0) {
            continue;
        }
        let bounds = dict_bounds(dict);
        if !bounds.meets_screenshot_threshold() {
            continue;
        }
        let Some(wid) = dict_i64(dict, "kCGWindowNumber") else {
            continue;
        };
        let Some(pid) = dict_i64(dict, "kCGWindowOwnerPID") else {
            continue;
        };
        let title = dict_string(dict, "kCGWindowName").unwrap_or_default();
        out.push(MacWindow {
            window_id: wid as u32,
            pid: pid as u32,
            app_name,
            title,
            bounds,
            layer,
        });
    }
    unsafe { CFRelease(list_ref as CFTypeRef) };
    out
}

fn try_launch_mac_app_background(app: &str) -> bool {
    let trimmed = app.trim();
    if trimmed.is_empty() || trimmed.parse::<u32>().is_ok() {
        return false;
    }
    let mut cmd = std::process::Command::new("/usr/bin/open");
    cmd.arg("-g");
    if trimmed.contains('/') {
        cmd.arg(trimmed);
    } else if trimmed.contains('.') && !trimmed.ends_with(".app") {
        cmd.arg("-b").arg(trimmed);
    } else {
        cmd.arg("-a").arg(trimmed);
    }
    cmd.status().is_ok_and(|s| s.success())
}

fn find_mac_window_in_list(windows: &[MacWindow], app: &str) -> Option<MacWindow> {
    let q = app.trim().to_ascii_lowercase();
    if let Ok(pid) = q.parse::<u32>() {
        if let Some(w) = windows.iter().find(|w| w.pid == pid) {
            return Some(w.clone());
        }
    }
    if let Some(w) = windows
        .iter()
        .find(|w| w.app_name.to_ascii_lowercase() == q)
    {
        return Some(w.clone());
    }
    windows
        .iter()
        .find(|w| {
            w.app_name.to_ascii_lowercase().contains(&q)
                || w.title.to_ascii_lowercase().contains(&q)
        })
        .cloned()
}

/// The window named by its id, or the application's current one without an id.
/// Input never moves on to another window when the named one is gone.
fn resolve_mac_target(app: &str, window_id: Option<&str>) -> CuaResult<MacWindow> {
    let win = resolve_mac_window(app, window_id)?;
    match window_id {
        Some(id) if id.trim() != win.window_id.to_string() => Err(CuaError::StaleElement(format!(
            "window {id} is closed, minimized or on another desktop; refresh listWindows"
        ))),
        _ => Ok(win),
    }
}

/// The control of the last observation, if the same one is still there.
fn find_ax_target(pid: u32, target: &ElementIdentity) -> CuaResult<AXUIElementRef> {
    let elem = find_ax_element_by_path(pid, &target.runtime_id)?;
    let role = ax_copy_string(elem, "AXRole").unwrap_or_else(|| "AXUnknown".into());
    if role == target.role && crate::contract::sha256_hex(&ax_name(elem)) == target.name_sha256 {
        return Ok(elem);
    }
    unsafe { CFRelease(elem) };
    Err(CuaError::StaleElement(format!(
        "element_index {} is now another control; refresh the AX tree before acting",
        target.index
    )))
}

fn resolve_mac_window(app: &str, window_id: Option<&str>) -> CuaResult<MacWindow> {
    let windows = enumerate_mac_windows();
    if let Some(wid) = window_id {
        let id = wid
            .trim()
            .parse::<u32>()
            .map_err(|_| CuaError::InvalidArgument(format!("invalid macOS window_id '{wid}'")))?;
        if let Some(found) = windows.iter().find(|w| w.window_id == id) {
            return Ok(found.clone());
        }
        // If the cached window closed or was replaced (e.g. Finder opening a
        // new search window), fall back to the app's current visible window.
        if !app.trim().is_empty() {
            if let Some(fallback) = find_mac_window_in_list(&windows, app) {
                return Ok(fallback);
            }
        }
        return Err(CuaError::NotFound(format!("window_id {id} not found")));
    }
    if let Some(w) = find_mac_window_in_list(&windows, app) {
        return Ok(w);
    }
    let locked = is_macos_screen_locked();
    if !locked && try_launch_mac_app_background(app) {
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let refreshed = enumerate_mac_windows();
            if let Some(w) = find_mac_window_in_list(&refreshed, app) {
                return Ok(w);
            }
        }
    }
    let lock_hint = if locked {
        " (macOS console session is currently locked)"
    } else {
        ""
    };
    Err(CuaError::NotFound(format!(
        "no visible macOS window matching '{app}'{lock_hint}"
    )))
}

fn is_bgra_uniform_black_or_transparent(bgra: &[u8]) -> bool {
    if bgra.len() < 4 {
        return true;
    }
    // Sample up to ~4096 evenly-spaced pixels so check stays sub-millisecond.
    let total_pixels = bgra.len() / 4;
    let step = (total_pixels / 4096).max(1);
    for px in (0..total_pixels).step_by(step) {
        let base = px * 4;
        let b = bgra[base];
        let g = bgra[base + 1];
        let r = bgra[base + 2];
        let a = bgra[base + 3];
        if a > 0 && (r > 2 || g > 2 || b > 2) {
            return false;
        }
    }
    true
}

fn capture_window_via_screencapture_cli(window_id: u32) -> CuaResult<ScreenshotPayload> {
    if std::env::var("CUA_DISABLE_SCREENCAPTURE")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
    {
        return Err(CuaError::Platform(
            "screencapture CLI fallback disabled via CUA_DISABLE_SCREENCAPTURE".into(),
        ));
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = std::env::temp_dir().join(format!(
        "dcl-cua-win-{}-{}-{}.png",
        std::process::id(),
        window_id,
        seq
    ));
    let output = std::process::Command::new("/usr/sbin/screencapture")
        .args(["-l", &window_id.to_string(), "-x", "-o", "-t", "png"])
        .arg(&tmp_path)
        .output()
        .map_err(|e| CuaError::Platform(format!("failed to spawn /usr/sbin/screencapture: {e}")))?;
    let bytes = std::fs::read(&tmp_path);
    let _ = std::fs::remove_file(&tmp_path);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CuaError::Platform(format!(
            "screencapture -l {window_id} failed ({}): {}",
            output.status,
            stderr.trim()
        )));
    }
    let png_bytes =
        bytes.map_err(|e| CuaError::Platform(format!("failed to read screencapture output: {e}")))?;
    let (pw, ph) = validate_png_dimensions(&png_bytes)?;
    Ok(ScreenshotPayload {
        png_bytes,
        width: pw,
        height: ph,
        mime_type: "image/png".to_string(),
    })
}

fn capture_mac_window_png(window_id: u32) -> CuaResult<(ScreenshotPayload, Vec<String>)> {
    let mut notes = Vec::new();
    let rect = CGRect::new(&CGPoint::new(0.0, 0.0), &CGSize::new(0.0, 0.0));
    let img = unsafe {
        CGWindowListCreateImage(
            rect,
            kCGWindowListOptionIncludingWindow,
            window_id,
            kCGWindowImageBoundsIgnoreFraming,
        )
    };
    if !img.is_null() {
        let cg_img = unsafe { CGImage::from_ptr(img) };
        let width = cg_img.width() as u32;
        let height = cg_img.height() as u32;
        let bytes_per_row = cg_img.bytes_per_row();
        let data = cg_img.data();
        let raw = data.bytes();

        let mut bgra = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for row in 0..(height as usize) {
            let start = row * bytes_per_row;
            let end = start + (width as usize) * 4;
            if end <= raw.len() {
                bgra.extend_from_slice(&raw[start..end]);
            }
        }
        let uniform_black = is_bgra_uniform_black_or_transparent(&bgra);
        if let Ok(png_bytes) = encode_bgra_to_png(width, height, &bgra) {
            if let Ok((pw, ph)) = validate_png_dimensions(&png_bytes) {
                if !uniform_black {
                    return Ok((
                        ScreenshotPayload {
                            png_bytes,
                            width: pw,
                            height: ph,
                            mime_type: "image/png".to_string(),
                        },
                        notes,
                    ));
                }
                // Try /usr/sbin/screencapture fallback when CGWindowListCreateImage yielded a black/transparent frame.
                if let Ok(cli_shot) = capture_window_via_screencapture_cli(window_id) {
                    notes.push(
                        "captured via /usr/sbin/screencapture fallback after CGWindowListCreateImage returned a black/transparent frame".to_string(),
                    );
                    return Ok((cli_shot, notes));
                }
                notes.push(
                    "captured window frame appears uniformly black/transparent (check screen lock or Screen Recording permission)".to_string(),
                );
                return Ok((
                    ScreenshotPayload {
                        png_bytes,
                        width: pw,
                        height: ph,
                        mime_type: "image/png".to_string(),
                    },
                    notes,
                ));
            }
        }
    }

    // Fallback to `/usr/sbin/screencapture -l <wid> -x -o` when CGWindowListCreateImage fails.
    match capture_window_via_screencapture_cli(window_id) {
        Ok(shot) => {
            notes.push("captured via /usr/sbin/screencapture fallback".to_string());
            Ok((shot, notes))
        }
        Err(cli_err) => Err(CuaError::PermissionDenied(format!(
            "CGWindowListCreateImage failed and screencapture fallback failed ({cli_err}); check Screen Recording permission"
        ))),
    }
}

fn ax_copy_string(elem: AXUIElementRef, attr: &str) -> Option<String> {
    let mut val: CFTypeRef = std::ptr::null();
    let k = CFString::new(attr);
    let err = unsafe { AXUIElementCopyAttributeValue(elem, k.as_concrete_TypeRef(), &mut val) };
    if err != K_AX_ERROR_SUCCESS || val.is_null() {
        return None;
    }
    if unsafe { CFGetTypeID(val) != CFString::type_id() } {
        unsafe { CFRelease(val) };
        return None;
    }
    let s = unsafe { CFString::wrap_under_create_rule(val as CFStringRef) };
    Some(s.to_string())
}

fn ax_copy_value_string(elem: AXUIElementRef, attr: &str) -> Option<String> {
    let mut val: CFTypeRef = std::ptr::null();
    let k = CFString::new(attr);
    let err = unsafe { AXUIElementCopyAttributeValue(elem, k.as_concrete_TypeRef(), &mut val) };
    if err != K_AX_ERROR_SUCCESS || val.is_null() {
        return None;
    }
    let tid = unsafe { CFGetTypeID(val) };
    if tid == CFString::type_id() {
        let s = unsafe { CFString::wrap_under_create_rule(val as CFStringRef) };
        return Some(s.to_string());
    }
    if tid == CFBoolean::type_id() {
        let b = unsafe { CFBoolean::wrap_under_create_rule(val as _) };
        return Some(if bool::from(b) { "true" } else { "false" }.to_string());
    }
    if tid == CFNumber::type_id() {
        let n = unsafe { CFNumber::wrap_under_create_rule(val as _) };
        if let Some(i) = n.to_i64() {
            return Some(i.to_string());
        }
        if let Some(f) = n.to_f64() {
            return Some(f.to_string());
        }
        return None;
    }
    unsafe { CFRelease(val) };
    None
}

fn ax_copy_bool(elem: AXUIElementRef, attr: &str) -> Option<bool> {
    let mut val: CFTypeRef = std::ptr::null();
    let k = CFString::new(attr);
    let err = unsafe { AXUIElementCopyAttributeValue(elem, k.as_concrete_TypeRef(), &mut val) };
    if err != K_AX_ERROR_SUCCESS || val.is_null() {
        return None;
    }
    if unsafe { CFGetTypeID(val) != CFBoolean::type_id() } {
        unsafe { CFRelease(val) };
        return None;
    }
    let b = unsafe { CFBoolean::wrap_under_create_rule(val as _) };
    Some(bool::from(b))
}

fn needs_text_area_focus(role: &str, focused: Option<bool>) -> bool {
    role == "AXTextArea" && focused == Some(false)
}

struct CfVisitedSet {
    buckets: HashMap<usize, Vec<CFTypeRef>>,
}

impl CfVisitedSet {
    fn new() -> Self {
        Self {
            buckets: HashMap::new(),
        }
    }

    /// Returns `true` if `elem` was not seen before and has been retained in the set.
    fn insert(&mut self, elem: CFTypeRef) -> bool {
        if elem.is_null() {
            return false;
        }
        let hash = unsafe { CFHash(elem) } as usize;
        let bucket = self.buckets.entry(hash).or_default();
        for &existing in bucket.iter() {
            if unsafe { CFEqual(existing, elem) } != 0 {
                return false;
            }
        }
        unsafe { CFRetain(elem) };
        bucket.push(elem);
        true
    }
}

impl Drop for CfVisitedSet {
    fn drop(&mut self) {
        for bucket in self.buckets.values() {
            for &elem in bucket {
                unsafe { CFRelease(elem) };
            }
        }
    }
}

fn ax_copy_actions(elem: AXUIElementRef) -> Vec<String> {
    let mut names: CFArrayRef = std::ptr::null();
    let err = unsafe { AXUIElementCopyActionNames(elem, &mut names) };
    if err != K_AX_ERROR_SUCCESS || names.is_null() {
        return Vec::new();
    }
    let count = unsafe { CFArrayGetCount(names) };
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let ptr = unsafe { CFArrayGetValueAtIndex(names, i) };
        if !ptr.is_null() {
            let s = unsafe { CFString::wrap_under_get_rule(ptr as CFStringRef) };
            out.push(s.to_string());
        }
    }
    unsafe { CFRelease(names as CFTypeRef) };
    out
}

fn check_secondary_action(action: &str, index: usize, err: AXError) -> CuaResult<()> {
    match err {
        K_AX_ERROR_SUCCESS => Ok(()),
        // A closing app may exit after performing the action but before replying.
        K_AX_ERROR_CANNOT_COMPLETE => Err(CuaError::UncertainDelivery(format!(
            "{action} on element_index {index} returned AXError {err}; check the target state before retrying"
        ))),
        // Finder can launch the app yet return attribute (not action) unsupported.
        K_AX_ERROR_ATTRIBUTE_UNSUPPORTED if action == "AXOpen" => {
            Err(CuaError::UncertainDelivery(format!(
                "AXOpen on element_index {index} returned AXError {err} but may have opened the target; check the target state before retrying"
            )))
        }
        _ => Err(CuaError::InvalidArgument(format!(
            "'{action}' failed or is not a valid secondary action for element_index {index} (AXError {err})"
        ))),
    }
}

fn ax_copy_frame(elem: AXUIElementRef) -> Rect {
    let mut pos_ref: CFTypeRef = std::ptr::null();
    let mut size_ref: CFTypeRef = std::ptr::null();
    let pos_k = CFString::new("AXPosition");
    let size_k = CFString::new("AXSize");
    let pos_err = unsafe {
        AXUIElementCopyAttributeValue(elem, pos_k.as_concrete_TypeRef(), &mut pos_ref)
    };
    let size_err = unsafe {
        AXUIElementCopyAttributeValue(elem, size_k.as_concrete_TypeRef(), &mut size_ref)
    };
    let mut pt = CGPoint::new(0.0, 0.0);
    let mut sz = CGSize::new(0.0, 0.0);
    let got_pos = pos_err == K_AX_ERROR_SUCCESS
        && !pos_ref.is_null()
        && unsafe { AXValueGetValue(pos_ref, K_AX_VALUE_CGPOINT_TYPE, &mut pt as *mut _ as *mut c_void) };
    let got_size = size_err == K_AX_ERROR_SUCCESS
        && !size_ref.is_null()
        && unsafe { AXValueGetValue(size_ref, K_AX_VALUE_CGSIZE_TYPE, &mut sz as *mut _ as *mut c_void) };
    if !pos_ref.is_null() {
        unsafe { CFRelease(pos_ref) };
    }
    if !size_ref.is_null() {
        unsafe { CFRelease(size_ref) };
    }
    if got_pos && got_size && sz.width > 0.0 && sz.height > 0.0 {
        Rect {
            x: pt.x.round() as i32,
            y: pt.y.round() as i32,
            width: sz.width.round() as i32,
            height: sz.height.round() as i32,
        }
    } else {
        Rect::default()
    }
}

fn ax_window_id(elem: AXUIElementRef) -> Option<u32> {
    let mut wid: u32 = 0;
    if unsafe { _AXUIElementGetWindow(elem, &mut wid) } == K_AX_ERROR_SUCCESS && wid != 0 {
        Some(wid)
    } else {
        None
    }
}

/// Resolves the specific `AXWindow` matching `target_window_id` (via `_AXUIElementGetWindow`)
/// or `target_title`, avoiding noisy system `AXMenuBar` walks.
fn find_scoped_ax_window(
    app_elem: AXUIElementRef,
    target_window_id: u32,
    target_title: &str,
) -> Option<(AXUIElementRef, isize)> {
    let mut wins_ref: CFTypeRef = std::ptr::null();
    let k = CFString::new("AXWindows");
    let err = unsafe {
        AXUIElementCopyAttributeValue(app_elem, k.as_concrete_TypeRef(), &mut wins_ref)
    };
    if err != K_AX_ERROR_SUCCESS || wins_ref.is_null() {
        return None;
    }
    if unsafe { CFGetTypeID(wins_ref) != CFArrayGetTypeID() } {
        unsafe { CFRelease(wins_ref) };
        return None;
    }
    let arr = wins_ref as CFArrayRef;
    let count = unsafe { CFArrayGetCount(arr) };
    let mut title_match: Option<(AXUIElementRef, isize)> = None;
    for i in 0..count {
        let win = unsafe { CFArrayGetValueAtIndex(arr, i) as AXUIElementRef };
        if win.is_null() {
            continue;
        }
        if ax_window_id(win) == Some(target_window_id) {
            unsafe { CFRetain(win) };
            if let Some((prev, _)) = title_match {
                unsafe { CFRelease(prev) };
            }
            unsafe { CFRelease(wins_ref) };
            return Some((win, i));
        }
        if title_match.is_none() && !target_title.is_empty() {
            if let Some(t) = ax_copy_string(win, "AXTitle") {
                if t == target_title {
                    unsafe { CFRetain(win) };
                    title_match = Some((win, i));
                }
            }
        }
    }
    unsafe { CFRelease(wins_ref) };
    title_match
}

fn ax_name(elem: AXUIElementRef) -> String {
    ax_copy_string(elem, "AXTitle")
        .or_else(|| ax_copy_string(elem, "AXDescription"))
        .unwrap_or_default()
}

fn walk_ax_tree(
    pid: u32,
    target_window_id: u32,
    target_title: &str,
    max_nodes: usize,
    max_depth: usize,
    mut described: Option<&mut Vec<serde_json::Value>>,
) -> CuaResult<(Vec<ElementNode>, bool, Vec<String>)> {
    require_ax_permission()?;
    let app_elem = unsafe { AXUIElementCreateApplication(pid as i32) };
    if app_elem.is_null() {
        return Err(CuaError::Platform("AXUIElementCreateApplication returned null".into()));
    }
    let mut nodes = Vec::new();
    let mut truncated = false;
    let mut notes = Vec::new();
    let mut visited = CfVisitedSet::new();

    // Window-scoped AX walk (inspired by cua-driver window_scope): walk the matched AXWindow
    // instead of the entire application + system menu bar whenever possible.
    let (root_elem, root_path, skip_menu_bar) =
        if let Some((win_elem, win_idx)) = find_scoped_ax_window(app_elem, target_window_id, target_title) {
            unsafe { CFRelease(app_elem) };
            // The order of AXWindows changes with the window in front.
            let root = match ax_window_id(win_elem) {
                Some(id) => format!("wid:{id}"),
                None => format!("w:{win_idx}"),
            };
            (win_elem, root, false)
        } else {
            notes.push(format!(
                "AXWindow for window_id {target_window_id} not exposed by app; walking non-menubar app children"
            ));
            (app_elem, "0".to_string(), true)
        };

    visited.insert(root_elem);
    let mut stack: Vec<(AXUIElementRef, String, usize, Option<usize>)> =
        vec![(root_elem, root_path, 0, None)];

    while let Some((elem, path_id, depth, parent)) = stack.pop() {
        if nodes.len() >= max_nodes {
            truncated = true;
            unsafe { CFRelease(elem) };
            continue;
        }
        if depth > max_depth {
            truncated = true;
            unsafe { CFRelease(elem) };
            continue;
        }

        let role = ax_copy_string(elem, "AXRole").unwrap_or_else(|| "AXUnknown".into());
        if skip_menu_bar && depth > 0 && role == "AXMenuBar" {
            unsafe { CFRelease(elem) };
            continue;
        }
        let subrole = ax_copy_string(elem, "AXSubrole").unwrap_or_default();
        let is_password = subrole == "AXSecureTextField";
        let name = ax_name(elem);
        let value = if is_password {
            None
        } else {
            ax_copy_value_string(elem, "AXValue")
        };
        let frame = ax_copy_frame(elem);
        let enabled = ax_copy_bool(elem, "AXEnabled").unwrap_or(true);
        let focused = ax_copy_bool(elem, "AXFocused").unwrap_or(false);
        if is_password && focused && enabled {
            if let Some(id) = ax_copy_string(elem, "AXIdentifier").filter(|s| !s.is_empty()) {
                notes.push(format!(
                    "Focused secure field [{}] AXIdentifier={id:?}",
                    nodes.len()
                ));
            }
        }
        let actions = ax_copy_actions(elem);
        let editable = role == "AXTextField" || role == "AXTextArea";

        let index = nodes.len();
        nodes.push(ElementNode {
            index,
            depth,
            role,
            name,
            value,
            automation_id: subrole,
            runtime_id: path_id.clone(),
            frame,
            actions,
            focused,
            enabled,
            editable,
            is_password,
        });
        if let Some(out) = described.as_deref_mut() {
            out.push(page::describe(elem, &nodes[index], parent));
        }

        if depth < max_depth {
            let mut children_ref: CFTypeRef = std::ptr::null();
            let k = CFString::new("AXChildren");
            let err = unsafe {
                AXUIElementCopyAttributeValue(elem, k.as_concrete_TypeRef(), &mut children_ref)
            };
            if err == K_AX_ERROR_SUCCESS && !children_ref.is_null() {
                if unsafe { CFGetTypeID(children_ref) == CFArrayGetTypeID() } {
                    let arr = children_ref as CFArrayRef;
                    let count = unsafe { CFArrayGetCount(arr) };
                    let mut children = Vec::with_capacity(count as usize);
                    for i in 0..count {
                        let child = unsafe { CFArrayGetValueAtIndex(arr, i) as AXUIElementRef };
                        if !child.is_null() && visited.insert(child) {
                            unsafe { CFRetain(child) };
                            children.push((child, format!("{path_id}.{i}")));
                        }
                    }
                    for (child, cid) in children.into_iter().rev() {
                        stack.push((child, cid, depth + 1, Some(index)));
                    }
                }
                unsafe { CFRelease(children_ref) };
            }
        }
        unsafe { CFRelease(elem) };
    }

    Ok((nodes, truncated, notes))
}

fn find_ax_element_by_path(pid: u32, path_id: &str) -> CuaResult<AXUIElementRef> {
    require_ax_permission()?;
    let mut current = unsafe { AXUIElementCreateApplication(pid as i32) };
    if current.is_null() {
        return Err(CuaError::Platform("AXUIElementCreateApplication returned null".into()));
    }
    let mut parts = path_id.split('.');
    let root_seg = parts.next().unwrap_or("0");
    if let Some(id) = root_seg.strip_prefix("wid:").and_then(|id| id.parse().ok()) {
        let found = find_scoped_ax_window(current, id, "");
        unsafe { CFRelease(current) };
        current = found
            .ok_or_else(|| CuaError::StaleElement("the window is gone; call get_app_state again".into()))?
            .0;
    } else if let Some(win_str) = root_seg.strip_prefix("w:") {
        let win_idx: isize = win_str.parse().map_err(|_| {
            unsafe { CFRelease(current) };
            CuaError::StaleElement(format!("invalid AX window path '{path_id}'"))
        })?;
        let mut wins_ref: CFTypeRef = std::ptr::null();
        let k = CFString::new("AXWindows");
        let err = unsafe {
            AXUIElementCopyAttributeValue(current, k.as_concrete_TypeRef(), &mut wins_ref)
        };
        unsafe { CFRelease(current) };
        if err != K_AX_ERROR_SUCCESS
            || wins_ref.is_null()
            || unsafe { CFGetTypeID(wins_ref) != CFArrayGetTypeID() }
        {
            if !wins_ref.is_null() {
                unsafe { CFRelease(wins_ref) };
            }
            return Err(CuaError::StaleElement(format!(
                "AX window path '{path_id}' no longer exists; call get_app_state again"
            )));
        }
        let arr = wins_ref as CFArrayRef;
        let count = unsafe { CFArrayGetCount(arr) };
        if win_idx < 0 || win_idx >= count {
            unsafe { CFRelease(wins_ref) };
            return Err(CuaError::StaleElement(format!(
                "AX window path '{path_id}' out of bounds; call get_app_state again"
            )));
        }
        let win = unsafe { CFArrayGetValueAtIndex(arr, win_idx) as AXUIElementRef };
        unsafe { CFRetain(win) };
        unsafe { CFRelease(wins_ref) };
        current = win;
    }
    for seg in parts {
        let idx: isize = seg.parse().map_err(|_| {
            unsafe { CFRelease(current) };
            CuaError::StaleElement(format!("invalid AX path '{path_id}'"))
        })?;
        let mut children_ref: CFTypeRef = std::ptr::null();
        let k = CFString::new("AXChildren");
        let err = unsafe {
            AXUIElementCopyAttributeValue(current, k.as_concrete_TypeRef(), &mut children_ref)
        };
        unsafe { CFRelease(current) };
        if err != K_AX_ERROR_SUCCESS
            || children_ref.is_null()
            || unsafe { CFGetTypeID(children_ref) != CFArrayGetTypeID() }
        {
            if !children_ref.is_null() {
                unsafe { CFRelease(children_ref) };
            }
            return Err(CuaError::StaleElement(format!(
                "AX element path '{path_id}' no longer exists; call get_app_state again"
            )));
        }
        let arr = children_ref as CFArrayRef;
        let count = unsafe { CFArrayGetCount(arr) };
        if idx < 0 || idx >= count {
            unsafe { CFRelease(children_ref) };
            return Err(CuaError::StaleElement(format!(
                "AX element path '{path_id}' out of bounds; call get_app_state again"
            )));
        }
        let child = unsafe { CFArrayGetValueAtIndex(arr, idx) as AXUIElementRef };
        unsafe { CFRetain(child) };
        unsafe { CFRelease(children_ref) };
        current = child;
    }
    Ok(current)
}

fn scroll_location(
    window: Rect,
    frame: Option<Rect>,
    x: Option<i32>,
    y: Option<i32>,
) -> CuaResult<CGPoint> {
    if let Some(frame) = frame {
        if !frame.is_valid() {
            return Err(CuaError::StaleElement(
                "scroll target has no valid AX frame".into(),
            ));
        }
        // AXPosition is already in screen coordinates.
        let (cx, cy) = frame.center();
        return Ok(CGPoint::new(cx as f64, cy as f64));
    }
    match (x, y) {
        (Some(x), Some(y)) => Ok(CGPoint::new(
            window.x as f64 + x as f64,
            window.y as f64 + y as f64,
        )),
        (None, None) => {
            let (cx, cy) = window.center();
            Ok(CGPoint::new(cx as f64, cy as f64))
        }
        _ => Err(CuaError::InvalidArgument(
            "coordinate scroll requires both x and y".into(),
        )),
    }
}

fn click_events(button: MouseButton, pt: CGPoint, double: bool) -> CuaResult<Vec<CGEvent>> {
    let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))?;
    let (down, up, btn) = match button {
        MouseButton::Left => (
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGMouseButton::Left,
        ),
        MouseButton::Right => (
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGMouseButton::Right,
        ),
        MouseButton::Middle => (
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGMouseButton::Center,
        ),
    };
    // Build the whole sequence before posting so a creation error can't leave a partial click.
    let count = if double { 2 } else { 1 };
    let mut events = Vec::with_capacity(count * 2);
    for state in 1..=count {
        for ty in [down, up] {
            let event = CGEvent::new_mouse_event(src.clone(), ty, pt, btn)
                .map_err(|_| CuaError::Platform("new_mouse_event failed".into()))?;
            event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, state as i64);
            events.push(event);
        }
    }
    Ok(events)
}

fn mac_keycode(key: &str) -> CuaResult<u16> {
    Ok(match key.trim().to_ascii_lowercase().as_str() {
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6,
        "x" => 7, "c" => 8, "v" => 9, "b" => 11, "q" => 12, "w" => 13, "e" => 14,
        "r" => 15, "y" => 16, "t" => 17, "1" => 18, "2" => 19, "3" => 20, "4" => 21,
        "6" => 22, "5" => 23, "=" | "+" | "plus" | "equal" => 24, "9" => 25,
        "7" => 26, "-" | "minus" => 27, "8" => 28, "0" => 29, "]" => 30, "o" => 31,
        "u" => 32, "[" => 33, "i" => 34, "p" => 35, "return" | "enter" => 36,
        "l" => 37, "j" => 38, "'" => 39, "k" => 40, ";" => 41, "\\" => 42,
        "," => 43, "/" => 44, "n" => 45, "m" => 46, "." => 47, "tab" => 48,
        "space" => 49, "`" => 50, "backspace" | "back" => 51, "escape" | "esc" => 53,
        "f5" => 96, "f6" => 97, "f7" => 98, "f3" => 99, "f8" => 100, "f9" => 101,
        "f11" => 103, "f10" => 109, "f12" => 111, "home" => 115,
        "pageup" | "page_up" => 116, "delete" | "del" | "forwarddelete" => 117,
        "f4" => 118, "end" => 119, "f2" => 120, "pagedown" | "page_down" => 121,
        "f1" => 122, "left" | "arrowleft" => 123, "right" | "arrowright" => 124,
        "down" | "arrowdown" => 125, "up" | "arrowup" => 126,
        other => {
            return Err(CuaError::InvalidArgument(format!(
                "unsupported macOS key '{other}'"
            )))
        }
    })
}

fn chord_flags(chord: &KeyChord) -> CGEventFlags {
    let mut flags = CGEventFlags::CGEventFlagNull;
    if chord.ctrl {
        flags |= CGEventFlags::CGEventFlagControl;
    }
    if chord.shift {
        flags |= CGEventFlags::CGEventFlagShift;
    }
    if chord.alt {
        flags |= CGEventFlags::CGEventFlagAlternate;
    }
    if chord.meta {
        flags |= CGEventFlags::CGEventFlagCommand;
    }
    flags
}

#[async_trait]
impl PlatformBackend for MacOsBackend {
    fn platform_name(&self) -> &'static str {
        "macos"
    }

    async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
        tokio::task::spawn_blocking(|| {
            let windows = enumerate_mac_windows();
            let mut by_pid: HashMap<u32, AppSummary> = HashMap::new();
            for w in windows {
                let entry = by_pid.entry(w.pid).or_insert_with(|| AppSummary {
                    name: w.app_name.clone(),
                    pid: w.pid,
                    bundle_id: None,
                    process_name: Some(w.app_name.clone()),
                    window_count: 0,
                });
                entry.window_count += 1;
            }
            Ok(by_pid.into_values().collect())
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn list_windows(&self, app: &str) -> CuaResult<Vec<WindowSummary>> {
        let app_owned = app.to_string();
        tokio::task::spawn_blocking(move || {
            // Enumeration must not reopen an application that just quit.
            let visible = enumerate_mac_windows();
            let Some(target) = find_mac_window_in_list(&visible, &app_owned) else {
                return Ok(Vec::new());
            };
            let mut windows: Vec<_> =
                visible.into_iter().filter(|w| w.pid == target.pid).collect();
            page::browsers_first(&mut windows);
            let windows = windows
                .into_iter()
                .map(|w| WindowSummary {
                    window_id: w.window_id.to_string(),
                    title: w.title,
                    pid: w.pid,
                    app_name: w.app_name,
                    bounds: w.bounds,
                    minimized: false,
                    focused: false,
                    layer: (w.layer != 0).then_some(w.layer),
                })
                .collect();
            Ok(windows)
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn get_app_state(&self, req: &ObserveRequest) -> CuaResult<AppSnapshot> {
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let _awake = DisplayAwakeGuard::hold();
            let win = resolve_mac_window(&req.app, req.window_id.as_deref())?;
            let mut notes = Vec::new();
            let (elements, tree_truncated, rendered_tree) = if req.include_ax {
                let (els, trunc, ax_notes) = walk_ax_tree(
                    win.pid,
                    win.window_id,
                    &win.title,
                    req.effective_max_nodes(),
                    req.max_tree_depth,
                    None,
                )?;
                notes.extend(ax_notes);
                let rendered = render_ax_tree(&els, req.text_limit, trunc);
                (els, trunc, rendered)
            } else {
                (Vec::new(), false, String::new())
            };

            if is_macos_screen_locked() {
                notes.push(
                    "macOS console session is locked (CGSSessionScreenIsLocked=true); screenshots may be black and non-active windows may be hidden".to_string(),
                );
            }
            let screenshot = if req.include_screenshot {
                match capture_mac_window_png(win.window_id) {
                    Ok((shot, cap_notes)) => {
                        notes.extend(cap_notes);
                        Some(shot)
                    }
                    Err(err) => {
                        notes.push(format!("screenshot unavailable: {err}"));
                        None
                    }
                }
            } else {
                None
            };

            Ok(AppSnapshot {
                app: win.app_name,
                pid: win.pid,
                window_id: win.window_id.to_string(),
                window_title: win.title,
                window_bounds: win.bounds,
                include_ax: req.include_ax,
                include_screenshot: req.include_screenshot,
                tree_truncated,
                elements,
                rendered_tree,
                screenshot,
                notes,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn get_ax_tree(&self, req: &ObserveRequest) -> CuaResult<StructuredSnapshot> {
        let req = req.clone();
        tokio::task::spawn_blocking(move || page::tree(&req))
            .await
            .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn activate_window(&self, app: &str, id: &str) -> CuaResult<ActionOutcome> {
        let (app, id) = (app.to_owned(), id.to_owned());
        tokio::task::spawn_blocking(move || page::activate(&app, &id))
            .await
            .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn open_url(&self, app: &str, id: Option<&str>, url: &str) -> CuaResult<String> {
        page::open_url(app, id, url).await
    }

    async fn click(
        &self,
        req: &ClickRequest,
        target: Option<&ElementIdentity>,
        _window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.cloned();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_target(&req.app, req.window_id.as_deref())?;
            let double = req.click_count == 2;
            let mut fallback_pt: Option<CGPoint> = None;
            let mut fallback_label: Option<String> = None;
            if let Some(ident) = target {
                let elem = find_ax_target(win.pid, &ident)?;
                // The control may have been disabled since the last snapshot.
                // Do not fall back to a coordinate click in that case.
                if ax_copy_bool(elem, "AXEnabled") == Some(false) {
                    unsafe { CFRelease(elem) };
                    return Err(CuaError::InvalidArgument(format!(
                        "element_index {} is disabled; refresh the AX tree before acting", ident.index
                    )));
                }
                // A double-click needs two numbered mouse pairs, not AX actions.
                let actions: &[&str] = if double {
                    &[]
                } else {
                    &["AXPress", "AXConfirm", "AXOpen"]
                };
                for &act in actions {
                    let k = CFString::new(act);
                    let err = unsafe { AXUIElementPerformAction(elem, k.as_concrete_TypeRef()) };
                    let result = check_secondary_action(act, ident.index, err);
                    if !matches!(result, Err(CuaError::InvalidArgument(_))) {
                        unsafe { CFRelease(elem) };
                        result?;
                        return Ok(ActionOutcome {
                            delivered: true,
                            summary: format!("performed {act} on element_index {}", ident.index),
                            note: None,
                            snapshot: None,
                        });
                    }
                }
                let live_frame = ax_copy_frame(elem);
                unsafe { CFRelease(elem) };
                if live_frame.is_valid() {
                    let (cx, cy) = live_frame.center();
                    fallback_pt = Some(CGPoint::new(cx as f64, cy as f64));
                    fallback_label = Some(format!(
                        "element_index {} center ({cx},{cy}) via CGEvent fallback",
                        ident.index
                    ));
                }
            }

            let (pt, summary_loc) = if let Some(pt) = fallback_pt {
                (pt, fallback_label.unwrap_or_else(|| "element center".into()))
            } else {
                let (rx, ry) = (
                    req.x.ok_or_else(|| CuaError::InvalidArgument("x required for coordinate click".into()))?,
                    req.y.ok_or_else(|| CuaError::InvalidArgument("y required for coordinate click".into()))?,
                );
                (
                    CGPoint::new((win.bounds.x + rx) as f64, (win.bounds.y + ry) as f64),
                    format!("({rx},{ry})"),
                )
            };
            for event in click_events(req.button, pt, double)? {
                win.target_pointer(&event);
                event.post_to_pid(win.pid as i32);
            }
            let action = if double { "double-click" } else { "click" };
            Ok(ActionOutcome {
                delivered: true,
                summary: format!(
                    "posted {:?} {action} to PID {} at {summary_loc}",
                    req.button, win.pid
                ),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn perform_secondary_action(
        &self,
        req: &SecondaryActionRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_target(&req.app, req.window_id.as_deref())?;
            let elem = find_ax_target(win.pid, &target)?;
            let k = CFString::new(&req.action);
            let err = unsafe { AXUIElementPerformAction(elem, k.as_concrete_TypeRef()) };
            unsafe { CFRelease(elem) };
            check_secondary_action(&req.action, target.index, err)?;
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("performed {} on element_index {}", req.action, target.index),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn scroll(
        &self,
        req: &ScrollRequest,
        target: Option<&ElementIdentity>,
        _window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.cloned();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_target(&req.app, req.window_id.as_deref())?;
            let frame = if let Some(ident) = target {
                let elem = find_ax_target(win.pid, &ident)?;
                let frame = ax_copy_frame(elem);
                unsafe { CFRelease(elem) };
                Some(frame)
            } else {
                None
            };
            let location = scroll_location(win.bounds, frame, req.x, req.y)?;
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))?;
            let lines = (req.pages * 10.0).round().max(1.0) as i32;
            let (dy, dx) = match req.direction {
                ScrollDirection::Up => (lines, 0),
                ScrollDirection::Down => (-lines, 0),
                ScrollDirection::Left => (0, lines),
                ScrollDirection::Right => (0, -lines),
            };
            let ev = CGEvent::new_scroll_event(src, ScrollEventUnit::LINE, 2, dy, dx, 0)
                .map_err(|_| CuaError::Platform("new_scroll_event failed".into()))?;
            ev.set_location(location);
            win.target_pointer(&ev);
            ev.post_to_pid(win.pid as i32);
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted scroll {:?} to PID {}", req.direction, win.pid),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn drag(&self, req: &DragRequest, _window_bounds: Rect) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_target(&req.app, req.window_id.as_deref())?;
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))?;
            let start = CGPoint::new((win.bounds.x + req.from_x) as f64, (win.bounds.y + req.from_y) as f64);
            let end = CGPoint::new((win.bounds.x + req.to_x) as f64, (win.bounds.y + req.to_y) as f64);
            let down = CGEvent::new_mouse_event(src.clone(), CGEventType::LeftMouseDown, start, CGMouseButton::Left)
                .map_err(|_| CuaError::Platform("drag down failed".into()))?;
            let dragged = CGEvent::new_mouse_event(src.clone(), CGEventType::LeftMouseDragged, end, CGMouseButton::Left)
                .map_err(|_| CuaError::Platform("drag move failed".into()))?;
            let up = CGEvent::new_mouse_event(src, CGEventType::LeftMouseUp, end, CGMouseButton::Left)
                .map_err(|_| CuaError::Platform("drag up failed".into()))?;
            for event in [down, dragged, up] {
                win.target_pointer(&event);
                event.post_to_pid(win.pid as i32);
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted drag to PID {}", win.pid),
                note: Some("Drag delivered via app_post (CGEvent::post_to_pid)".into()),
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn type_text(&self, req: &TypeTextRequest) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_target(&req.app, req.window_id.as_deref())?;
            page::check_keyboard(&win)?;
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))?;
            let utf16: Vec<u16> = req.text.encode_utf16().collect();
            let ev = CGEvent::new_keyboard_event(src, 0, true)
                .map_err(|_| CuaError::Platform("new_keyboard_event failed".into()))?;
            ev.set_string_from_utf16_unchecked(&utf16);
            ev.post_to_pid(win.pid as i32);
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted {} UTF-16 code units to PID {}", utf16.len(), win.pid),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn press_key(&self, req: &PressKeyRequest) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_target(&req.app, req.window_id.as_deref())?;
            page::check_keyboard(&win)?;
            let chord = parse_key_chord(&req.key)?;
            let keycode = mac_keycode(&chord.key)?;
            let flags = chord_flags(&chord);
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))?;
            let down = CGEvent::new_keyboard_event(src.clone(), keycode, true)
                .map_err(|_| CuaError::Platform("key down failed".into()))?;
            let up = CGEvent::new_keyboard_event(src, keycode, false)
                .map_err(|_| CuaError::Platform("key up failed".into()))?;
            if chord.has_modifiers() {
                down.set_flags(flags);
                up.set_flags(flags);
            }
            let _ = EventField::KEYBOARD_EVENT_AUTOREPEAT;
            down.post_to_pid(win.pid as i32);
            up.post_to_pid(win.pid as i32);
            if chord.meta {
                // Chrome runs shortcuts through its menu, after text that was
                // sent right behind them: Cmd+A would select too late.
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted key '{}' to PID {}", req.key, win.pid),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn set_value(
        &self,
        req: &SetValueRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_target(&req.app, req.window_id.as_deref())?;
            let elem = find_ax_target(win.pid, &target)?;
            let attr = CFString::new("AXValue");
            if ax_copy_bool(elem, "AXEnabled") == Some(false) {
                unsafe { CFRelease(elem) };
                return Err(CuaError::InvalidArgument(format!(
                    "element_index {} is disabled; refresh the AX tree before acting",
                    target.index
                )));
            }
            let mut settable = false;
            let err = unsafe {
                AXUIElementIsAttributeSettable(elem, attr.as_concrete_TypeRef(), &mut settable)
            };
            if err != K_AX_ERROR_SUCCESS || !settable {
                unsafe { CFRelease(elem) };
                return Err(CuaError::InvalidArgument(format!(
                    "element_index {} AXValue is not settable",
                    target.index
                )));
            }
            // WebKit can acknowledge AXValue but discard it on an unfocused editor.
            // Request focus on the same element, never click or replay the write.
            if needs_text_area_focus(&target.role, ax_copy_bool(elem, "AXFocused")) {
                let focus = CFString::new("AXFocused");
                let yes = CFBoolean::true_value();
                unsafe {
                    AXUIElementSetAttributeValue(
                        elem,
                        focus.as_concrete_TypeRef(),
                        yes.as_CFTypeRef(),
                    );
                }
            }
            let val = CFString::new(&req.value);
            let set_err = unsafe {
                AXUIElementSetAttributeValue(
                    elem,
                    attr.as_concrete_TypeRef(),
                    val.as_concrete_TypeRef() as CFTypeRef,
                )
            };
            unsafe { CFRelease(elem) };
            if set_err != K_AX_ERROR_SUCCESS {
                return Err(CuaError::Platform(format!(
                    "AXUIElementSetAttributeValue failed (AXError {set_err})"
                )));
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("set AXValue on element_index {}", target.index),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn read_element_value(
        &self,
        app: &str,
        window_id: Option<&str>,
        target: &ElementIdentity,
    ) -> CuaResult<Option<String>> {
        if target.is_password {
            return Ok(None);
        }
        let app = app.to_string();
        let window_id = window_id.map(ToOwned::to_owned);
        let target = target.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_window(&app, window_id.as_deref())?;
            let elem = find_ax_target(win.pid, &target)?;
            let val = ax_copy_value_string(elem, "AXValue");
            unsafe { CFRelease(elem) };
            Ok(val)
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn create_desktop(&self, name: Option<&str>) -> CuaResult<DesktopInfo> {
        let mut guard = self.virtual_display.lock().await;
        if let Some(existing) = guard.as_ref() {
            return Ok(DesktopInfo {
                name: existing.name.clone(),
                desktop_path: format!("display:{}", existing.display_id),
                active: true,
            });
        }
        if unsafe { dc_virtual_display_is_supported() } == 0 {
            return Err(CuaError::Unsupported(
                "CGVirtualDisplay is unavailable on this macOS version".into(),
            ));
        }
        let label = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("DeepSeek Code Desktop")
            .to_string();
        let c_name = std::ffi::CString::new(label.clone())
            .map_err(|_| CuaError::InvalidArgument("desktop name contains NUL byte".into()))?;
        let mut handle: *mut c_void = std::ptr::null_mut();
        let display_id = unsafe {
            dc_virtual_display_create(c_name.as_ptr(), 1440, 900, 60.0, &mut handle)
        };
        if display_id == 0 || handle.is_null() {
            return Err(CuaError::Platform(
                "failed to create macOS CGVirtualDisplay".into(),
            ));
        }
        let info = DesktopInfo {
            name: label.clone(),
            desktop_path: format!("display:{display_id}"),
            active: true,
        };
        *guard = Some(MacVirtualDisplay {
            name: label,
            display_id,
            handle: handle as usize,
            launched_pids: Vec::new(),
        });
        Ok(info)
    }

    async fn launch_in_desktop(
        &self,
        command: &str,
        args: &[String],
    ) -> CuaResult<LaunchedProcess> {
        let mut guard = self.virtual_display.lock().await;
        let vd = guard.as_mut().ok_or_else(|| {
            CuaError::InvalidArgument(
                "no active virtual display; call create_desktop first".into(),
            )
        })?;
        let cmd = command.trim();
        if cmd.is_empty() {
            return Err(CuaError::InvalidArgument("command is required".into()));
        }
        // Launch in background without stealing foreground focus (`open -g -a <app>`).
        let child = if cmd.ends_with(".app") || !cmd.contains('/') {
            let mut proc_cmd = std::process::Command::new("/usr/bin/open");
            proc_cmd.arg("-g").arg("-a").arg(cmd);
            if !args.is_empty() {
                proc_cmd.arg("--args").args(args);
            }
            proc_cmd.spawn()
        } else {
            std::process::Command::new(cmd).args(args).spawn()
        }
        .map_err(|e| CuaError::Platform(format!("failed to launch '{cmd}': {e}")))?;

        let pid = child.id();
        vd.launched_pids.push(pid);
        Ok(LaunchedProcess {
            pid,
            command: cmd.to_string(),
            desktop_path: format!("display:{}", vd.display_id),
        })
    }

    async fn close_desktop(&self, terminate_processes: bool) -> CuaResult<DesktopCloseOutcome> {
        let prev = self.virtual_display.lock().await.take();
        let Some(mut vd) = prev else {
            return Ok(DesktopCloseOutcome {
                closed: false,
                desktop_name: None,
                terminated_pids: Vec::new(),
            });
        };
        let mut terminated = Vec::new();
        if terminate_processes {
            for pid in vd.launched_pids.drain(..) {
                let _ = std::process::Command::new("/bin/kill")
                    .arg("-TERM")
                    .arg(pid.to_string())
                    .status();
                terminated.push(pid);
            }
        }
        let name = vd.name.clone();
        drop(vd);
        Ok(DesktopCloseOutcome {
            closed: true,
            desktop_name: Some(name),
            terminated_pids: terminated,
        })
    }

    async fn diagnostics(&self) -> CuaResult<serde_json::Value> {
        tokio::task::spawn_blocking(|| {
            let accessibility_trusted = unsafe { AXIsProcessTrusted() };
            let screen_recording_granted = unsafe { CGPreflightScreenCaptureAccess() };
            let screen_locked = is_macos_screen_locked();
            let visible_window_count = enumerate_mac_windows().len();
            let mut hints = Vec::new();
            if !accessibility_trusted {
                hints.push(
                    "Grant Accessibility permission: System Settings -> Privacy & Security -> Accessibility -> enable your terminal/host app".to_string(),
                );
            }
            if !screen_recording_granted {
                hints.push(
                    "Grant Screen Recording permission: System Settings -> Privacy & Security -> Screen & System Audio Recording -> enable your terminal/host app (then restart the terminal)".to_string(),
                );
            }
            if screen_locked {
                hints.push(
                    "Unlock the macOS desktop session (CGSSessionScreenIsLocked=true); screenshots are black and non-active windows are hidden while locked".to_string(),
                );
            }
            let ready = accessibility_trusted && screen_recording_granted && !screen_locked;
            Ok(serde_json::json!({
                "platform": "macos",
                "supports_secure_field_v1": true,
                "accessibility_trusted": accessibility_trusted,
                "screen_recording_granted": screen_recording_granted,
                "screen_locked": screen_locked,
                "visible_window_count": visible_window_count,
                "ready": ready,
                "hints": hints,
            }))
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn global_control(&self, action: &GlobalAction) -> CuaResult<Option<ScreenshotPayload>> {
        let action = action.clone();
        tokio::task::spawn_blocking(move || global::run(&action))
            .await
            .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn request_permission(&self, kind: &str) -> CuaResult<serde_json::Value> {
        let kind_owned = kind.trim().to_ascii_lowercase();
        let opened = tokio::task::spawn_blocking(move || match kind_owned.as_str() {
            "accessibility" | "ax" => std::process::Command::new("/usr/bin/open")
                .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
                .status()
                .is_ok_and(|s| s.success()),
            "screen_recording" | "screenshots" | "screen" => {
                let granted = unsafe { CGRequestScreenCaptureAccess() };
                if !granted {
                    let _ = std::process::Command::new("/usr/bin/open")
                        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
                        .status();
                }
                true
            }
            _ => false,
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?;

        Ok(serde_json::json!({
            "platform": "macos",
            "kind": kind,
            "opened": opened,
            "diagnostics": self.diagnostics().await?,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_value_only_requests_focus_for_unfocused_text_areas() {
        assert!(needs_text_area_focus("AXTextArea", Some(false)));
        assert!(!needs_text_area_focus("AXTextArea", Some(true)));
        assert!(!needs_text_area_focus("AXTextArea", None));
        assert!(!needs_text_area_focus("AXTextField", Some(false)));
        assert!(!needs_text_area_focus("AXSlider", Some(false)));
    }

    #[tokio::test]
    async fn listing_absent_windows_returns_an_empty_snapshot() {
        let windows = MacOsBackend::new()
            .list_windows("com.deepseek.nonexistent-window-list-fixture")
            .await
            .unwrap();
        assert!(windows.is_empty());
    }

    #[test]
    fn scroll_targets_window_point_or_absolute_ax_center() {
        let window = Rect {
            x: -800,
            y: 30,
            width: 800,
            height: 600,
        };
        let frame = Rect {
            x: -310,
            y: 100,
            width: 100,
            height: 80,
        };
        let pt = scroll_location(window, None, Some(600), Some(300)).unwrap();
        assert_eq!((pt.x, pt.y), (-200.0, 330.0));
        let pt = scroll_location(window, Some(frame), None, None).unwrap();
        assert_eq!((pt.x, pt.y), (-260.0, 140.0));
        let pt = scroll_location(window, None, None, None).unwrap();
        assert_eq!((pt.x, pt.y), (-400.0, 330.0));
        assert!(scroll_location(window, None, Some(1), None).is_err());
        assert!(scroll_location(window, Some(Rect { width: 0, ..frame }), None, None).is_err());
    }

    #[test]
    fn pid_pointer_events_keep_screen_and_window_locations() {
        let window = MacWindow {
            window_id: 292,
            pid: 1,
            app_name: String::new(),
            title: String::new(),
            bounds: Rect {
                x: -500,
                y: 468,
                width: 520,
                height: 292,
            },
            layer: 0,
        };
        let point = CGPoint::new(-482.0, 547.0);
        let mut events = click_events(MouseButton::Left, point, true).unwrap();
        let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState).unwrap();
        let scroll = CGEvent::new_scroll_event(src, ScrollEventUnit::LINE, 2, -10, 0, 0).unwrap();
        scroll.set_location(point);
        events.push(scroll);
        for event in events {
            window.target_pointer(&event);
            assert_eq!(event.get_integer_value_field(WINDOW_NUMBER), 292);
            let screen = event.location();
            assert_eq!((screen.x, screen.y), (point.x, point.y));
            let local = unsafe { CGEventGetWindowLocation(event.as_ptr()) };
            assert_eq!((local.x, local.y), (18.0, 79.0));
        }
    }

    #[test]
    fn double_click_numbers_both_down_and_up_without_posting() {
        let point = CGPoint::new(100.0, 120.0);
        for double in [false, true] {
            let events = click_events(MouseButton::Left, point, double).unwrap();
            assert_eq!(events.len(), if double { 4 } else { 2 });
            for (i, event) in events.iter().enumerate() {
                let ty = if i % 2 == 0 {
                    CGEventType::LeftMouseDown
                } else {
                    CGEventType::LeftMouseUp
                };
                assert_eq!(event.get_type() as u32, ty as u32);
                assert_eq!(
                    event.get_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE),
                    1 + i as i64 / 2
                );
            }
        }
    }

    #[test]
    fn secondary_action_open_attribute_error_is_uncertain() {
        let err = check_secondary_action("AXOpen", 96, -25205).unwrap_err();
        let CuaError::UncertainDelivery(detail) = err else {
            panic!("expected uncertain delivery, got {err}");
        };
        assert!(detail.contains("AXOpen on element_index 96"));
        assert!(detail.contains("AXError -25205"));
        assert!(detail.contains("check the target state before retrying"));
    }

    #[test]
    fn missing_ax_reply_stops_click_fallback() {
        for action in ["AXPress", "AXConfirm", "AXOpen"] {
            assert!(matches!(
                check_secondary_action(action, 17, -25204),
                Err(CuaError::UncertainDelivery(_))
            ));
        }
    }

    #[test]
    fn secondary_action_preserves_success_and_other_failures() {
        check_secondary_action("AXOpen", 96, 0).unwrap();
        for (action, code) in [("AXOpen", -25206), ("AXOther", -25205)] {
            assert!(matches!(
                check_secondary_action(action, 96, code),
                Err(CuaError::InvalidArgument(_))
            ));
        }
    }

    #[test]
    fn uniform_black_detector_identifies_blank_and_non_blank_frames() {
        let black = vec![0u8; 4 * 100];
        assert!(is_bgra_uniform_black_or_transparent(&black));

        let mut visible = vec![0u8; 4 * 100];
        visible[40] = 120;
        visible[41] = 180;
        visible[42] = 240;
        visible[43] = 255;
        assert!(!is_bgra_uniform_black_or_transparent(&visible));
    }

    #[test]
    fn cf_visited_set_deduplicates_equal_cf_objects() {
        let mut set = CfVisitedSet::new();
        let a = CFString::new("same-ax-element");
        let b = CFString::new("same-ax-element");
        let c = CFString::new("other-ax-element");

        assert!(set.insert(a.as_concrete_TypeRef() as CFTypeRef));
        assert!(
            !set.insert(a.as_concrete_TypeRef() as CFTypeRef),
            "re-inserting identical CF reference should be detected as a cycle"
        );
        assert!(
            !set.insert(b.as_concrete_TypeRef() as CFTypeRef),
            "equal CF object should be deduplicated via CFHash + CFEqual"
        );
        assert!(set.insert(c.as_concrete_TypeRef() as CFTypeRef));
        assert!(!set.insert(std::ptr::null()));
    }

    #[test]
    fn screen_lock_query_does_not_panic() {
        let _locked: bool = is_macos_screen_locked();
    }
}
