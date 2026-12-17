//! Whole-screen capture and global mouse/keyboard input. Unlike the window
//! tools, these move the user's pointer and type into whatever has focus.

use super::*;
use crate::contract::{is_denied_password_manager, GlobalAction};
use core_graphics::display::CGDisplay;
use core_graphics::event::CGEventTapLocation;
use core_graphics::window::kCGWindowImageNominalResolution;
use std::sync::Mutex;

/// The button held by `MouseDown`; moves become drags until `MouseUp`.
static HELD_BUTTON: Mutex<Option<MouseButton>> = Mutex::new(None);

fn source() -> CuaResult<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))
}

fn require_unlocked() -> CuaResult<()> {
    if is_macos_screen_locked() {
        return Err(CuaError::PermissionDenied(
            "the macOS desktop is locked; unlock it before using the screen, mouse or keyboard"
                .into(),
        ));
    }
    Ok(())
}

fn deny_protected(window: Option<&MacWindow>) -> CuaResult<()> {
    match window {
        Some(w) if is_denied_password_manager(&w.app_name) => Err(CuaError::SafetyDenied(format!(
            "global input to password manager '{}' is not allowed",
            w.app_name
        ))),
        _ => Ok(()),
    }
}

/// Windows arrive front to back, so the first hit is the one that gets the click.
fn window_at(windows: &[MacWindow], point: CGPoint) -> Option<&MacWindow> {
    windows.iter().find(|w| {
        let b = w.bounds;
        point.x >= b.x as f64
            && point.y >= b.y as f64
            && point.x < (b.x + b.width) as f64
            && point.y < (b.y + b.height) as f64
    })
}

fn capture_screen() -> CuaResult<ScreenshotPayload> {
    if !unsafe { CGPreflightScreenCaptureAccess() } {
        return Err(CuaError::PermissionDenied(
            "macOS Screen Recording permission not granted. Run 'dcl cua setup' in a local macOS terminal".into(),
        ));
    }
    // Nominal resolution: one image pixel is one point, the unit of mouse
    // coordinates, so a position read from the image can be clicked as is.
    let image = unsafe {
        CGWindowListCreateImage(
            CGDisplay::main().bounds(),
            kCGWindowListOptionOnScreenOnly,
            kCGNullWindowID,
            kCGWindowImageNominalResolution,
        )
    };
    if image.is_null() {
        return Err(CuaError::Platform("full-screen capture returned no image".into()));
    }
    let image = unsafe { CGImage::from_ptr(image) };
    let (width, height) = (image.width(), image.height());
    let data = image.data();
    let raw = data.bytes();
    let mut bgra = Vec::with_capacity(width * height * 4);
    for row in raw.chunks(image.bytes_per_row()).take(height) {
        bgra.extend_from_slice(row.get(..width * 4).ok_or_else(|| {
            CuaError::Platform("full-screen capture returned a short image".into())
        })?);
    }
    if is_bgra_uniform_black_or_transparent(&bgra) {
        return Err(CuaError::Platform(
            "full-screen capture is black; check that the display is awake and Screen Recording is granted".into(),
        ));
    }
    let png_bytes = encode_bgra_to_png(width as u32, height as u32, &bgra)?;
    Ok(ScreenshotPayload {
        png_bytes,
        width: width as u32,
        height: height as u32,
        mime_type: "image/png".into(),
    })
}

fn button(action: &GlobalAction) -> CuaResult<MouseButton> {
    match action.button.as_deref().unwrap_or("Left") {
        "Left" => Ok(MouseButton::Left),
        "Right" => Ok(MouseButton::Right),
        "Middle" => Ok(MouseButton::Middle),
        other => Err(CuaError::InvalidArgument(format!(
            "mouse button '{other}' is not supported on macOS"
        ))),
    }
}

fn move_event(point: CGPoint, held: Option<MouseButton>) -> CuaResult<CGEvent> {
    let (ty, btn) = match held {
        None => (CGEventType::MouseMoved, CGMouseButton::Left),
        Some(MouseButton::Left) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
        Some(MouseButton::Right) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
        Some(MouseButton::Middle) => (CGEventType::OtherMouseDragged, CGMouseButton::Center),
    };
    CGEvent::new_mouse_event(source()?, ty, point, btn)
        .map_err(|_| CuaError::Platform("new_mouse_event failed".into()))
}

/// A key or chord as its modifier flags and the key itself.
fn key_events(key: &str, states: &[bool]) -> CuaResult<Vec<CGEvent>> {
    let (keycode, flags) = match modifier_keycode(key) {
        Some(code) => (code, None),
        None => {
            let chord = parse_key_chord(key)?;
            let flags = chord.has_modifiers().then(|| chord_flags(&chord));
            (mac_keycode(&chord.key)?, flags)
        }
    };
    states
        .iter()
        .map(|&down| {
            let event = CGEvent::new_keyboard_event(source()?, keycode, down)
                .map_err(|_| CuaError::Platform("new_keyboard_event failed".into()))?;
            if let Some(flags) = flags {
                event.set_flags(flags);
            }
            Ok(event)
        })
        .collect()
}

fn modifier_keycode(key: &str) -> Option<u16> {
    Some(match key.trim().to_ascii_lowercase().as_str() {
        "super" | "meta" | "win" | "cmd" | "command" => 55,
        "shift" => 56,
        "capslock" | "caps_lock" => 57,
        "alt" | "option" => 58,
        "control" | "ctrl" => 59,
        _ => return None,
    })
}

/// A keyboard event carries at most 20 UTF-16 units; characters stay whole.
fn text_chunks(text: &str) -> Vec<Vec<u16>> {
    let mut chunks: Vec<Vec<u16>> = Vec::new();
    for ch in text.chars() {
        let mut units = [0; 2];
        let units = ch.encode_utf16(&mut units);
        match chunks.last_mut() {
            Some(last) if last.len() + units.len() <= 20 => last.extend_from_slice(units),
            _ => chunks.push(units.to_vec()),
        }
    }
    chunks
}

fn text_events(text: &str) -> CuaResult<Vec<CGEvent>> {
    let mut events = Vec::new();
    for chunk in text_chunks(text) {
        for down in [true, false] {
            let event = CGEvent::new_keyboard_event(source()?, 0, down)
                .map_err(|_| CuaError::Platform("new_keyboard_event failed".into()))?;
            // Held modifiers must not turn text into shortcuts.
            event.set_flags(CGEventFlags::CGEventFlagNull);
            event.set_string_from_utf16_unchecked(&chunk);
            events.push(event);
        }
    }
    Ok(events)
}

pub(super) fn run(action: &GlobalAction) -> CuaResult<Option<ScreenshotPayload>> {
    require_unlocked()?;
    let kind = action.action_type.as_str();
    if kind == "Screenshot" {
        return capture_screen().map(Some);
    }
    require_ax_permission()?;

    // Build every event before posting, so an error cannot leave half an action.
    let windows = mac_windows_front_to_back();
    let required = |value: &Option<String>, name: &str| {
        value.clone().filter(|v| !v.is_empty()).ok_or_else(|| {
            CuaError::InvalidArgument(format!("{kind} requires `{name}`"))
        })
    };
    let mut held = HELD_BUTTON.lock().unwrap_or_else(|e| e.into_inner());
    let mut next_held = *held;
    let mut events = Vec::new();
    if kind.starts_with("Mouse") {
        let point = match action.coordinate {
            Some(c) => CGPoint::new(c.x as f64, c.y as f64),
            None if kind == "MouseMove" => {
                return Err(CuaError::InvalidArgument("MouseMove requires `coordinate`".into()))
            }
            None => CGEvent::new(source()?)
                .map_err(|_| CuaError::Platform("cannot read the pointer position".into()))?
                .location(),
        };
        // Releasing is always allowed: a held button must not get stuck.
        if kind != "MouseMove" && kind != "MouseUp" {
            deny_protected(window_at(&windows, point))?;
        }
        if action.coordinate.is_some() {
            events.push(move_event(point, *held)?);
        }
        match kind {
            "MouseMove" => {}
            "MouseClick" => events.extend(click_events(button(action)?, point, false)?),
            "MouseDown" => {
                let button = button(action)?;
                events.extend(click_events(button, point, false)?.into_iter().take(1));
                next_held = Some(button);
            }
            "MouseUp" => {
                events.extend(click_events(button(action)?, point, false)?.into_iter().skip(1));
                next_held = None;
            }
            "MouseScroll" => {
                // Positive amounts scroll down and right.
                let (y, x) = (action.scroll_y.unwrap_or(0), action.scroll_x.unwrap_or(0));
                let event =
                    CGEvent::new_scroll_event(source()?, ScrollEventUnit::LINE, 2, -y, -x, 0)
                        .map_err(|_| CuaError::Platform("new_scroll_event failed".into()))?;
                events.push(event);
            }
            _ => return Err(unknown(kind)),
        }
    } else {
        if kind != "KeyUp" {
            let focused = windows.iter().find(|w| w.layer == 0);
            deny_protected(focused)?;
        }
        events = match kind {
            "TypeText" => text_events(&required(&action.text, "text")?)?,
            "KeyPress" => {
                let key = required(&action.key, "key")?;
                // A single character is typed as is, whatever the keyboard layout.
                if key.chars().count() == 1 {
                    text_events(&key)?
                } else {
                    key_events(&key, &[true, false])?
                }
            }
            "KeyDown" => key_events(&required(&action.key, "key")?, &[true])?,
            "KeyUp" => key_events(&required(&action.key, "key")?, &[false])?,
            _ => return Err(unknown(kind)),
        };
    }
    for event in events {
        event.post(CGEventTapLocation::HID);
        // Let WindowServer update the pointer and modifiers between events.
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    *held = next_held;
    Ok(None)
}

fn unknown(kind: &str) -> CuaError {
    CuaError::InvalidArgument(format!("unknown action_type: {kind}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(app: &str, layer: i64, x: i32) -> MacWindow {
        MacWindow {
            window_id: 1,
            pid: 1,
            app_name: app.into(),
            title: String::new(),
            bounds: Rect { x, y: 0, width: 100, height: 100 },
            layer,
        }
    }

    #[test]
    fn the_front_window_decides_whether_a_click_is_allowed() {
        let windows = [window("Dialog", 8, 0), window("1Password", 0, 50)];
        let at = |x| window_at(&windows, CGPoint::new(x, 10.0));
        assert!(deny_protected(at(60.0)).is_ok());
        assert!(deny_protected(at(120.0)).is_err());
        assert!(deny_protected(at(400.0)).is_ok());
    }

    #[test]
    fn long_text_is_split_without_breaking_characters() {
        let text = "a".repeat(19) + "😀b";
        let chunks = text_chunks(&text);
        assert_eq!(chunks.iter().map(Vec::len).collect::<Vec<_>>(), [19, 3]);
        assert_eq!(String::from_utf16(&chunks.concat()).unwrap(), text);
    }

    #[test]
    fn keys_chords_and_modifiers_have_events() {
        assert_eq!(key_events("Cmd+C", &[true, false]).unwrap().len(), 2);
        assert_eq!(key_events("shift", &[true]).unwrap().len(), 1);
        assert!(key_events("printscreen", &[true]).is_err());
    }
}
