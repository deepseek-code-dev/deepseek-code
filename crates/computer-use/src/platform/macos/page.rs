//! What page locators need on macOS: controls described as on Linux, a browser
//! window's address through Apple events, and where the keyboard goes.
use super::*;
use crate::contract::{sha256_hex, truncate_text, StructuredSnapshot, TextLimit};
use serde_json::{json, Value};
use std::time::Duration;

/// The name AT-SPI has for the same kind of control; locators know those.
fn role_name(role: &str, subrole: &str) -> String {
    let name = match (role, subrole) {
        (_, "AXSecureTextField") => "password text",
        (_, "AXSwitch") => "switch",
        (_, "AXToggle" | "AXToggleButton") => "toggle button",
        (_, "AXTabButton") => "page tab",
        (_, "AXApplicationDialog") => "dialog",
        (_, "AXApplicationAlertDialog" | "AXApplicationAlert") => "alert",
        ("AXWindow", _) => "frame",
        ("AXWebArea", _) => "document web",
        ("AXButton", _) => "push button",
        ("AXMenuButton", _) => "push button menu",
        ("AXPopUpButton" | "AXComboBox", _) => "combo box",
        ("AXTextField" | "AXTextArea", _) => "entry",
        ("AXCheckBox", _) => "check box",
        ("AXRadioButton", _) => "radio button",
        ("AXLink", _) => "link",
        ("AXStaticText", _) => "static",
        ("AXHeading", _) => "heading",
        ("AXImage", _) => "image",
        ("AXMenuItem", _) => "menu item",
        ("AXIncrementor", _) => "spin button",
        ("AXSlider", _) => "slider",
        ("AXRow", _) => "table row",
        ("AXCell", _) => "table cell",
        ("AXGroup", _) => "section",
        _ => return role.trim_start_matches("AX").to_ascii_lowercase(),
    };
    name.to_owned()
}

/// A page address without credentials, query data or fragment.
fn route(url: &str) -> Option<&str> {
    let base = url.split(['?', '#']).next()?;
    let rest = base
        .strip_prefix("https://")
        .or_else(|| base.strip_prefix("http://"))?;
    let host = rest.split('/').next()?;
    let bad = host.is_empty()
        || host.contains('@')
        || base.contains('\\')
        || base.chars().any(char::is_control);
    (!bad).then_some(base)
}

fn copy_url(elem: AXUIElementRef) -> Option<String> {
    let mut value: CFTypeRef = std::ptr::null();
    let key = CFString::new("AXURL");
    let err =
        unsafe { AXUIElementCopyAttributeValue(elem, key.as_concrete_TypeRef(), &mut value) };
    if err != K_AX_ERROR_SUCCESS || value.is_null() {
        return None;
    }
    // SAFETY: the value is owned here and its type is checked first.
    unsafe {
        if CFGetTypeID(value) == core_foundation::url::CFURL::type_id() {
            let url = core_foundation::url::CFURL::wrap_under_create_rule(value as _);
            return Some(url.get_string().to_string());
        }
        CFRelease(value);
    }
    None
}

fn settable(elem: AXUIElementRef, attr: &str) -> bool {
    let key = CFString::new(attr);
    let mut yes = false;
    let err = unsafe { AXUIElementIsAttributeSettable(elem, key.as_concrete_TypeRef(), &mut yes) };
    err == K_AX_ERROR_SUCCESS && yes
}

/// The public description of a control, read while its element is at hand.
pub(super) fn describe(elem: AXUIElementRef, node: &ElementNode, parent: Option<usize>) -> Value {
    let role = role_name(&node.role, &node.automation_id);
    let on = |attr| ax_copy_bool(elem, attr) == Some(true);
    let mut states = vec!["showing", "visible"];
    let mut text = node.value.clone();
    let ticked = text.as_deref().is_some_and(|v| v == "1" || v == "true");
    match role.as_str() {
        "check box" | "radio button" | "switch" => {
            states.extend(ticked.then_some("checked"));
            text = None;
        }
        "toggle button" => {
            states.extend(ticked.then_some("pressed"));
            text = None;
        }
        "page tab" => {
            states.extend((ticked || on("AXSelected")).then_some("selected"));
            text = None;
        }
        "menu item" => states.extend(on("AXSelected").then_some("selected")),
        "document web" => states.extend(on("AXElementBusy").then_some("busy")),
        "dialog" | "alert" => states.extend(on("AXModal").then_some("modal")),
        // The value is the level.
        "heading" => text = None,
        "entry" | "password text" | "combo box" => {
            states.extend(on("AXRequired").then_some("required"));
            let invalid = ax_copy_string(elem, "AXInvalid");
            states.extend(invalid.filter(|v| v != "false").map(|_| "invalid"));
        }
        _ => {}
    }
    if matches!(role.as_str(), "push button" | "push button menu" | "combo box" | "link") {
        states.extend(on("AXExpanded").then_some("expanded"));
    }
    let mut name = node.name.clone();
    if name.is_empty() && node.editable {
        name = ax_copy_string(elem, "AXPlaceholderValue").unwrap_or_default();
    }
    let url = matches!(role.as_str(), "document web" | "link")
        .then(|| copy_url(elem))
        .flatten();
    let interfaces: &[&str] = if node.editable && !node.is_password && settable(elem, "AXValue") {
        &["EditableText"]
    } else {
        &[]
    };
    let primary = ["AXPress", "AXConfirm", "AXOpen"]
        .into_iter()
        .find(|a| node.actions.iter().any(|have| have == a));
    let mut out = json!({
        "index":node.index, "id":sha256_hex(&node.runtime_id), "parent":parent,
        "role":role, "depth":node.depth, "states":states, "enabled":node.enabled,
        "editable":node.editable, "focused":node.focused, "is_password":node.is_password,
    });
    if !node.is_password {
        out["name"] = name.into();
        out["text"] = text.into();
        out["interfaces"] = json!(interfaces);
        out["url"] = url.as_deref().and_then(route).into();
        out["actions"] = json!(node.actions);
        out["primary_action"] = primary.into();
    }
    out
}

/// Names that Chrome leaves to the text inside, positions inside the window,
/// and the caller's length limit.
fn finish(nodes: &mut [Value], elements: &[ElementNode], origin: Rect, limit: TextLimit) {
    for i in 0..nodes.len() {
        let role = nodes[i]["role"].as_str().unwrap_or_default();
        if nodes[i]["name"] == "" && matches!(role, "heading" | "link" | "push button") {
            let inner = elements[i + 1..]
                .iter()
                .take_while(|n| n.depth > elements[i].depth)
                .filter(|n| n.role == "AXStaticText")
                .filter_map(|n| n.value.as_deref().map(str::trim).filter(|v| !v.is_empty()))
                .collect::<Vec<_>>()
                .join(" ");
            nodes[i]["name"] = inner.into();
        }
    }
    for (node, element) in nodes.iter_mut().zip(elements) {
        let mut frame = element.frame;
        if frame.is_valid() {
            frame.x -= origin.x;
            frame.y -= origin.y;
        }
        node["frame"] = json!(frame);
        if node["is_password"] == true {
            continue;
        }
        let mut clipped = false;
        for key in ["name", "text"] {
            if let Some(full) = node[key].as_str() {
                let short = truncate_text(full, limit);
                clipped |= short != full;
                node[key] = short.into();
            }
        }
        node["text_truncated"] = clipped.into();
    }
}

pub(super) fn tree(req: &ObserveRequest) -> CuaResult<StructuredSnapshot> {
    let _awake = DisplayAwakeGuard::hold();
    let win = resolve_mac_target(&req.app, req.window_id.as_deref())?;
    let mut nodes = Vec::new();
    let (elements, tree_truncated, notes) = walk_ax_tree(
        win.pid,
        win.window_id,
        &win.title,
        req.effective_max_nodes(),
        req.max_tree_depth,
        Some(&mut nodes),
    )?;
    finish(&mut nodes, &elements, win.bounds, req.text_limit);
    Ok(StructuredSnapshot {
        window_focused: has_keyboard(&win),
        nodes,
        snapshot: AppSnapshot {
            app: win.app_name,
            pid: win.pid,
            window_id: win.window_id.to_string(),
            window_title: win.title,
            window_bounds: win.bounds,
            include_ax: true,
            include_screenshot: false,
            tree_truncated,
            elements,
            rendered_tree: String::new(),
            screenshot: None,
            notes,
        },
    })
}

/// The window of this process that takes the keys, if the process is in front.
fn keyboard_window(pid: u32) -> Option<u32> {
    let app = unsafe { AXUIElementCreateApplication(pid as i32) };
    if app.is_null() {
        return None;
    }
    let front = ax_copy_bool(app, "AXFrontmost") == Some(true);
    let mut focused: CFTypeRef = std::ptr::null();
    let key = CFString::new("AXFocusedWindow");
    let err =
        unsafe { AXUIElementCopyAttributeValue(app, key.as_concrete_TypeRef(), &mut focused) };
    let mut id = None;
    if err == K_AX_ERROR_SUCCESS && !focused.is_null() {
        id = ax_window_id(focused);
        unsafe { CFRelease(focused) };
    }
    unsafe { CFRelease(app) };
    id.filter(|_| front)
}

/// Whether keys sent to the application arrive in this window.
fn has_keyboard(win: &MacWindow) -> bool {
    keyboard_window(win.pid) == Some(win.window_id)
}

pub(super) fn is_chromium(app_name: &str) -> bool {
    app_name == "Chromium" || app_name.starts_with("Google Chrome")
}

/// Chrome shows bubbles, such as "Can't update Chrome", as windows of their
/// own above the browser window. Only the latter has a toolbar.
fn has_toolbar(win: &MacWindow) -> bool {
    walk_ax_tree(win.pid, win.window_id, &win.title, 400, 8, None)
        .is_ok_and(|(nodes, ..)| nodes.iter().any(|node| node.role == "AXToolbar"))
}

/// Puts the browser windows of a Chromium process before its bubbles.
pub(super) fn browsers_first(windows: &mut [MacWindow]) {
    if windows.len() > 1 && windows.iter().all(|w| is_chromium(&w.app_name)) {
        windows.sort_by_cached_key(|w| !has_toolbar(w));
    }
}

/// Chrome drops keys for a window without the keyboard, and macOS still
/// reports them as sent. Say so instead of claiming a delivery.
pub(super) fn check_keyboard(win: &MacWindow) -> CuaResult<()> {
    if !is_chromium(&win.app_name) || has_keyboard(win) {
        return Ok(());
    }
    Err(CuaError::Unsupported(
        "on macOS a browser window takes keys only while it is in front; nothing was sent. \
         fill(), setValue(), click() and goto() work without that, so submit a form with its \
         button, or call app.activateWindow() first if the user may be interrupted"
            .into(),
    ))
}

/// Raises a window among those of its process, which also comes to the front
/// with `front`.
fn raise(pid: u32, window_id: u32, front: bool) -> CuaResult<()> {
    let app_elem = unsafe { AXUIElementCreateApplication(pid as i32) };
    if app_elem.is_null() {
        return Err(CuaError::Platform("the application is gone".into()));
    }
    let yes = CFBoolean::true_value();
    if let Some((elem, _)) = find_scoped_ax_window(app_elem, window_id, "") {
        let (raise, main) = (CFString::new("AXRaise"), CFString::new("AXMain"));
        unsafe {
            AXUIElementPerformAction(elem, raise.as_concrete_TypeRef());
            AXUIElementSetAttributeValue(elem, main.as_concrete_TypeRef(), yes.as_CFTypeRef());
            CFRelease(elem);
        }
    }
    let key = CFString::new("AXFrontmost");
    unsafe {
        if front {
            AXUIElementSetAttributeValue(app_elem, key.as_concrete_TypeRef(), yes.as_CFTypeRef());
        }
        CFRelease(app_elem);
    }
    Ok(())
}

/// Chrome raises the window that gets an address. Someone working in another
/// window of the same Chrome gets the keyboard back at once.
async fn give_back(pid: u32, before: Option<u32>, target: Option<u32>) {
    let Some(before) = before.filter(|id| Some(*id) != target) else {
        return;
    };
    let _ = tokio::task::spawn_blocking(move || {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_millis(600) {
            // None: another application is in front by now and stays there.
            if keyboard_window(pid).is_some_and(|now| now != before) {
                let _ = raise(pid, before, false);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    })
    .await;
}

pub(super) fn activate(app: &str, id: &str) -> CuaResult<ActionOutcome> {
    require_ax_permission()?;
    let win = resolve_mac_target(app, Some(id))?;
    if !has_keyboard(&win) {
        raise(win.pid, win.window_id, true)?;
        let start = std::time::Instant::now();
        while !has_keyboard(&win) {
            if start.elapsed() > Duration::from_secs(2) {
                return Err(CuaError::Platform(
                    "macOS did not bring the window to the front".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(ActionOutcome {
        delivered: true,
        summary: format!("window {id} has the keyboard"),
        note: None,
        snapshot: None,
    })
}

/// Gives the address to one process. Several copies of Chrome can run, and a
/// name or bundle would reach any of them; only ScriptingBridge takes a
/// process id. Failures are kept in `lastError`, not thrown.
const OPEN_URL: &str = r#"ObjC.import('ScriptingBridge');
function run(argv) {
  const [pid, url, title, ...box] = argv, [x, y, width, height] = box.map(Number);
  const app = $.SBApplication.applicationWithProcessIdentifier(Number(pid));
  if (app.isNil()) return 'windows 0';
  const check = object => {
    const error = object.lastError;
    if (!error.isNil()) throw Error(`${ObjC.unwrap(error.localizedDescription)} (${error.code})`);
  };
  const get = (object, key) => { const value = object.valueForKey(key); check(object); return value; };
  const open = window => {
    const tab = get(window, 'activeTab');
    tab.setValueForKey($(url), 'URL');
    check(tab);
  };
  const windows = get(app, 'windows');
  if (!box.length) {
    const made = app.classForScriptingClass('window').alloc.init;
    windows.addObject(made);
    check(app);
    if (url) open(made);
    return 'ok';
  }
  const all = windows.get;
  check(app);
  let hits = [];
  for (let i = 0; i < all.count; i++) {
    const window = all.objectAtIndex(i), b = get(window, 'bounds').rectValue;
    if (b.origin.x === x && b.origin.y === y && b.size.width === width && b.size.height === height) hits.push(window);
  }
  if (hits.length > 1) hits = hits.filter(w => ObjC.unwrap(get(get(w, 'activeTab'), 'title')) === title);
  if (hits.length !== 1) return 'windows ' + hits.length;
  open(hits[0]);
  return 'ok';
}"#;

async fn apple_event(win: &MacWindow, args: &[String]) -> CuaResult<()> {
    let run = tokio::process::Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", OPEN_URL])
        .arg(win.pid.to_string())
        .args(args)
        .env("LC_ALL", "en_US.UTF-8")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let denied = || {
        CuaError::PermissionDenied(format!(
            "macOS has not allowed DeepSeek Computer Use to control {0}. Ask the user to choose \
             Allow in the prompt on the Mac, or to turn on {0} under System Settings > Privacy & \
             Security > Automation > DeepSeek Computer Use; nothing was opened",
            win.app_name
        ))
    };
    // The first event waits for the user to answer the system's prompt.
    let out = tokio::time::timeout(Duration::from_secs(25), run)
        .await
        .map_err(|_| denied())?
        .map_err(|e| CuaError::Platform(format!("osascript: {e}")))?;
    let said = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let error = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if out.status.success() && said == "ok" {
        return Ok(());
    }
    if error.contains("-1743") || error.contains("-1744") {
        return Err(denied());
    }
    Err(match said.strip_prefix("windows ") {
        Some("0") => CuaError::StaleElement("the browser window moved or closed; nothing was opened".into()),
        Some(n) => CuaError::NotFound(format!(
            "{n} browser windows share this position and title, so none was chosen; move one of them"
        )),
        None => CuaError::Platform(format!("the browser refused the address: {}", truncate_text(&error, TextLimit::Chars(300)))),
    })
}

/// Opens `url` in the given window, or in a new one that stays behind.
/// Returns the window's id.
pub(super) async fn open_url(app: &str, id: Option<&str>, url: &str) -> CuaResult<String> {
    let blank = url == "about:blank" && id.is_none();
    if !blank && route(url).is_none() {
        return Err(CuaError::InvalidArgument("an http or https address is required".into()));
    }
    let (name, wanted) = (app.to_owned(), id.map(ToOwned::to_owned));
    let (win, before, keyboard) = tokio::task::spawn_blocking(move || {
        let win = resolve_mac_target(&name, wanted.as_deref())?;
        let all = enumerate_mac_windows().into_iter().map(|w| w.window_id);
        let keyboard = keyboard_window(win.pid);
        CuaResult::Ok((win, all.collect::<Vec<_>>(), keyboard))
    })
    .await
    .map_err(|e| CuaError::Platform(e.to_string()))??;
    if !is_chromium(&win.app_name) {
        return Err(CuaError::Unsupported("only Chrome and Chromium windows take an address".into()));
    }
    if id.is_some() {
        let b = win.bounds;
        let numbers = [b.x, b.y, b.width, b.height].map(|n| n.to_string());
        let args: Vec<_> = [url.to_owned(), win.title.clone()].into_iter().chain(numbers).collect();
        let done = apple_event(&win, &args).await;
        give_back(win.pid, keyboard, Some(win.window_id)).await;
        done?;
        return Ok(win.window_id.to_string());
    }
    apple_event(&win, &[if blank { String::new() } else { url.to_owned() }]).await?;
    give_back(win.pid, keyboard, None).await;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let found = tokio::task::spawn_blocking(enumerate_mac_windows)
            .await
            .map_err(|e| CuaError::Platform(e.to_string()))?
            .into_iter()
            .find(|w| {
                w.pid == win.pid && w.layer == 0 && !before.contains(&w.window_id) && has_toolbar(w)
            });
        if let Some(new) = found {
            return Ok(new.window_id.to_string());
        }
    }
    Err(CuaError::NotFound("the new browser window did not appear".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(index: usize, depth: usize, role: &str, name: &str, value: Option<&str>) -> ElementNode {
        ElementNode {
            index,
            depth,
            role: role.into(),
            name: name.into(),
            value: value.map(Into::into),
            automation_id: String::new(),
            runtime_id: format!("wid:7.{index}"),
            frame: Rect { x: 110, y: 220, width: 30, height: 20 },
            actions: vec![],
            focused: false,
            enabled: true,
            editable: false,
            is_password: false,
        }
    }

    #[test]
    fn roles_match_the_ones_locators_know() {
        for (role, subrole, name) in [
            ("AXTextField", "", "entry"),
            ("AXTextField", "AXSecureTextField", "password text"),
            ("AXRadioButton", "AXTabButton", "page tab"),
            ("AXGroup", "AXApplicationDialog", "dialog"),
            ("AXSplitGroup", "", "splitgroup"),
        ] {
            assert_eq!(role_name(role, subrole), name);
        }
    }

    #[test]
    fn names_come_from_the_text_inside_and_frames_from_the_window() {
        let elements = [
            element(0, 0, "AXHeading", "", Some("1")),
            element(1, 1, "AXStaticText", "", Some("Sign ")),
            element(2, 1, "AXStaticText", "", Some("in")),
            element(3, 0, "AXStaticText", "", Some("other")),
        ];
        let mut nodes: Vec<_> = elements
            .iter()
            .map(|n| json!({"role":role_name(&n.role, ""), "name":n.name, "text":n.value, "is_password":false}))
            .collect();
        let origin = Rect { x: 100, y: 200, width: 500, height: 400 };
        finish(&mut nodes, &elements, origin, TextLimit::Chars(4));
        assert_eq!(nodes[0]["name"], "Sign...");
        assert_eq!(nodes[0]["text_truncated"], true);
        assert_eq!(nodes[0]["frame"]["x"], 10);
        assert_eq!(nodes[0]["frame"]["y"], 20);
    }

    #[test]
    fn only_web_addresses_are_opened_or_shown() {
        assert_eq!(route("https://example.org/a?q=1#x"), Some("https://example.org/a"));
        for url in ["file:///etc/passwd", "javascript:alert(1)", "https://a:b@host/", "chrome://settings"] {
            assert_eq!(route(url), None, "{url}");
        }
    }
}
