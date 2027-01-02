use super::{delivered, X11WindowInfo};
use crate::contract::{
    ActionOutcome, CuaError, CuaResult, ElementIdentity, ElementNode, ObserveRequest, Rect,
};
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;
use tokio::task::JoinSet;
use zbus::{proxy::CacheProperties, zvariant::OwnedObjectPath, Connection, Proxy};

mod structured;

const NULL_PATH: &str = "/org/a11y/atspi/null";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const ACTION: &str = "org.a11y.atspi.Action";
const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
type Object = (String, OwnedObjectPath);

/// AtspiRole names in numeric order. AccessKit programs (egui and others) answer
/// GetRole but not GetRoleName.
const ROLE_NAMES: &str = "\
    invalid, accelerator label, alert, animation, arrow, calendar, canvas, check box, check \
    menu item, color chooser, column header, combo box, date editor, desktop icon, desktop \
    frame, dial, dialog, directory pane, drawing area, file chooser, filler, focus \
    traversable, font chooser, frame, glass pane, html container, icon, image, internal \
    frame, label, layered pane, list, list item, menu, menu bar, menu item, option pane, \
    page tab, page tab list, panel, password text, popup menu, progress bar, push button, \
    radio button, radio menu item, root pane, row header, scroll bar, scroll pane, \
    separator, slider, spin button, split pane, status bar, table, table cell, table column \
    header, table row header, tearoff menu item, terminal, text, toggle button, tool bar, \
    tool tip, tree, tree table, unknown, viewport, window, extended, header, footer, \
    paragraph, ruler, application, autocomplete, editbar, embedded, entry, chart, caption, \
    document frame, heading, page, section, redundant object, form, link, input method \
    window, table row, tree item, document spreadsheet, document presentation, document \
    text, document web, document email, comment, list box, grouping, image map, \
    notification, info bar, level bar, title bar, block quote, audio, video, definition, \
    article, landmark, log, marquee, math, rating, timer, static, math fraction, math root, \
    subscript, superscript, description list, description term, description value, footnote, \
    content deletion, content insertion, mark, suggestion, push button menu";

fn role_name(role: u32) -> &'static str {
    ROLE_NAMES
        .split(", ")
        .nth(role as usize)
        .unwrap_or("unknown")
}

fn axerr(e: impl std::fmt::Display) -> CuaError {
    CuaError::Platform(format!("AT-SPI2: {e}"))
}

/// A program may destroy a control at any moment, also between two calls about it.
fn vanished(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::MethodError(name, ..) => {
            name.as_str() == "org.freedesktop.DBus.Error.UnknownObject"
        }
        zbus::Error::FDO(e) => matches!(**e, zbus::fdo::Error::UnknownObject(_)),
        _ => false,
    }
}

/// `axerr` for a call about one control: StaleElement when the control is gone.
fn control_err(e: zbus::Error) -> CuaError {
    if vanished(&e) {
        CuaError::StaleElement("AT-SPI2 control vanished; observe again".into())
    } else {
        axerr(e)
    }
}

async fn session_address() -> CuaResult<String> {
    let session = Connection::session().await.map_err(axerr)?;
    let bus = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
        .await
        .map_err(axerr)?;
    bus.call("GetAddress", &()).await.map_err(axerr)
}

// X11 properties can be written by other clients. Accept only one local socket,
// never a transport list, a launcher or a relative path.
fn local_address(addr: &str) -> CuaResult<zbus::Address> {
    let invalid = || axerr("expected one local Unix accessibility bus");
    let options = addr.strip_prefix("unix:").ok_or_else(invalid)?;
    if addr.len() > 4096 || addr.contains(';') || addr.chars().any(char::is_control) {
        return Err(invalid());
    }
    let mut socket = false;
    let mut guid = false;
    for opt in options.split(',') {
        match opt.split_once('=') {
            Some(("path", val)) if !socket && val.starts_with('/') => socket = true,
            Some(("abstract", val)) if !socket && !val.is_empty() => socket = true,
            Some(("guid", _)) if !guid => guid = true,
            _ => return Err(invalid()),
        }
    }
    addr.parse().map_err(|_| invalid())
}

async fn proxy<'a>(
    conn: &Connection,
    obj: &'a Object,
    interface: &'static str,
) -> CuaResult<Proxy<'a>> {
    zbus::proxy::Builder::new(conn)
        .destination(obj.0.as_str())
        .map_err(axerr)?
        .path(obj.1.as_str())
        .map_err(axerr)?
        .interface(interface)
        .map_err(axerr)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(axerr)
}

async fn applications(conn: &Connection) -> CuaResult<Vec<(u32, Object)>> {
    let registry = Proxy::new(
        conn,
        "org.a11y.atspi.Registry",
        "/org/a11y/atspi/accessible/root",
        ACCESSIBLE,
    )
    .await
    .map_err(axerr)?;
    // GetChildren is a(so), not an array of strings. Resolve unique names on the
    // accessibility bus itself, not the session bus or the AX application's Name.
    let children: Vec<Object> = registry.call("GetChildren", &()).await.map_err(axerr)?;
    let dbus = Proxy::new(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await
    .map_err(axerr)?;
    let mut apps = Vec::new();
    for obj in children {
        if !obj.0.starts_with(':') {
            continue;
        }
        let pid: u32 = dbus
            .call("GetConnectionUnixProcessID", &(obj.0.as_str(),))
            .await
            .map_err(axerr)?;
        apps.push((pid, obj));
    }
    Ok(apps)
}

struct Registry {
    conn: Connection,
    apps: Vec<(u32, Object)>,
    source: &'static str,
}

async fn open_registry(addr: &str, source: &'static str) -> CuaResult<Registry> {
    let conn = zbus::connection::Builder::address(local_address(addr)?)
        .map_err(axerr)?
        .build()
        .await
        .map_err(|_| axerr(format!("cannot connect to {source} accessibility bus")))?;
    let uid = std::fs::metadata("/proc/self").map_err(axerr)?.uid();
    if conn.peer_creds().await.map_err(axerr)?.unix_user_id() != Some(uid) {
        return Err(axerr("accessibility bus belongs to another user"));
    }
    let apps = applications(&conn).await?;
    Ok(Registry { conn, apps, source })
}

async fn registry(x11: Option<&str>, matches: impl Fn(u32) -> bool) -> CuaResult<Registry> {
    // An explicit override is a boundary, not a hint. Never try another bus if
    // it is invalid, unreachable or does not contain this process.
    if let Some(addr) = std::env::var_os("AT_SPI_BUS_ADDRESS") {
        let addr = addr
            .to_str()
            .ok_or_else(|| axerr("invalid AT_SPI_BUS_ADDRESS"))?;
        return open_registry(addr, "environment").await;
    }

    // GTK and Electron may use the display's registry instead of the user's
    // session registry. Only fall back during discovery, never after selecting
    // a PID (even if its title or geometry subsequently fails to match).
    let mut display = None;
    if let Some(addr) = x11 {
        if let Ok(Ok(bus)) =
            tokio::time::timeout(Duration::from_secs(1), open_registry(addr, "x11")).await
        {
            if bus.apps.iter().any(|(pid, _)| matches(*pid)) {
                return Ok(bus);
            }
            display = Some(bus);
        }
    }
    let addr = match session_address().await {
        Ok(addr) => addr,
        Err(err) => return display.ok_or(err),
    };
    if x11 == Some(addr.as_str()) {
        if let Some(bus) = display {
            return Ok(bus);
        }
    }
    open_registry(&addr, "session")
        .await
        .or_else(|err| display.ok_or(err))
}

pub(super) async fn registered(
    wins: &[X11WindowInfo],
    x11: Option<&str>,
) -> CuaResult<(bool, &'static str)> {
    let matches = |pid| wins.iter().any(|w| w.summary.pid == pid);
    let bus = registry(x11, matches).await?;
    Ok((bus.apps.iter().any(|(pid, _)| matches(*pid)), bus.source))
}

async fn extents(conn: &Connection, obj: &Object) -> CuaResult<Rect> {
    let component = proxy(conn, obj, "org.a11y.atspi.Component").await?;
    // One (iiii) struct in screen coordinates (ATSPI_COORD_TYPE_SCREEN = 0).
    let ((x, y, width, height),): ((i32, i32, i32, i32),) = component
        .call("GetExtents", &(0u32,))
        .await
        .map_err(control_err)?;
    Ok(Rect {
        x,
        y,
        width,
        height,
    })
}

pub(super) const TITLE_MISMATCH: &str = "no unique title and geometry match";

/// Chrome adds the state of the page to the accessible title only: "Page -
/// Network error - Google Chrome" for the window "Page - Google Chrome".
fn annotated(accessible: &str, shown: &str) -> bool {
    shown.rsplit_once(" - ").is_some_and(|(page, app)| {
        accessible
            .strip_prefix(page)
            .and_then(|rest| rest.strip_suffix(app))
            .is_some_and(|state| state.len() > 6 && state.starts_with(" - ") && state.ends_with(" - "))
    })
}

async fn window_root(bus: &Registry, win: &X11WindowInfo) -> CuaResult<Object> {
    let conn = &bus.conn;
    let s = &win.summary;
    if win.ambiguous_geometry {
        return Err(CuaError::NotFound(
            "indistinguishable X11 windows for this PID".into(),
        ));
    }
    let mut matched = None;
    // AccessKit windows have no name of their own. Their position alone decides,
    // and only while it fits exactly one window.
    let mut unnamed = Vec::new();
    let mut registered = false;
    for (pid, app) in &bus.apps {
        if *pid != s.pid {
            continue;
        }
        registered = true;
        let acc = proxy(conn, app, ACCESSIBLE).await?;
        let windows: Vec<Object> = acc.call("GetChildren", &()).await.map_err(axerr)?;
        for window in windows {
            if window.0 != app.0 {
                continue;
            }
            let acc = proxy(conn, &window, ACCESSIBLE).await?;
            let title: String = match acc.get_property("Name").await {
                Ok(title) => title,
                Err(error) if vanished(&error) => continue,
                Err(error) => return Err(axerr(error)),
            };
            let named = title == s.title || annotated(&title, &s.title);
            if !named && !title.is_empty() {
                continue;
            }
            let frame = match extents(conn, &window).await {
                Err(CuaError::StaleElement(_)) => continue,
                frame => frame?,
            };
            if frame != s.bounds && frame != win.frame {
                continue;
            }
            if !named {
                unnamed.push(window);
                continue;
            }
            if matched.replace(window).is_some() {
                return Err(CuaError::NotFound(
                    "multiple matching AT-SPI windows".into(),
                ));
            }
        }
    }
    if matched.is_none() && unnamed.len() == 1 && !win.shared_position {
        matched = unnamed.pop();
    }
    matched.ok_or_else(|| {
        if registered {
            CuaError::NotFound(format!(
                "{TITLE_MISMATCH} for PID {} window {}",
                s.pid, s.window_id
            ))
        } else {
            axerr(format!(
                "PID {} is not registered on the {} accessibility bus, so its controls cannot be read; it joins when it is restarted",
                s.pid, bus.source
            ))
        }
    })
}

// Chrome can return empty localized names in GetActions even when GetName
// exposes real actions. Keep the original DoAction indices across unnamed slots.
async fn actions(act: &Proxy<'_>) -> CuaResult<Vec<(i32, String)>> {
    let count: i32 = act.get_property("NActions").await.map_err(axerr)?;
    let mut result = Vec::new();
    for index in 0..count.min(64) {
        let name: String = act.call("GetName", &(index,)).await.map_err(axerr)?;
        if !name.trim().is_empty() {
            result.push((index, name));
        }
    }
    Ok(result)
}

fn select_action<'a>(
    actions: &'a [(i32, String)],
    requested: Option<&str>,
) -> CuaResult<&'a (i32, String)> {
    let mut matches = actions.iter().filter(|(index, name)| match requested {
        None => *index == 0,
        Some(action) => name.eq_ignore_ascii_case(action),
    });
    match (matches.next(), matches.next()) {
        (Some(entry), None) => Ok(entry),
        _ => Err(CuaError::Unsupported(
            "no unique matching AT-SPI2 action; no pointer fallback".into(),
        )),
    }
}

async fn action_names(conn: &Connection, obj: &Object) -> Vec<String> {
    let query = async {
        let act = proxy(conn, obj, ACTION).await?;
        actions(&act).await
    };
    match tokio::time::timeout(Duration::from_millis(250), query).await {
        Ok(Ok(entries)) => entries.into_iter().map(|(_, name)| name).collect(),
        _ => Vec::new(), // Action is optional; a broken node must not lose the tree.
    }
}

/// What a text field or a terminal shows. Optional, like the actions.
async fn text_content(conn: &Connection, obj: &Object) -> Option<String> {
    let query = async {
        let text = proxy(conn, obj, "org.a11y.atspi.Text").await.ok()?;
        let content: String = text.call("GetText", &(0i32, -1i32)).await.ok()?;
        Some(content).filter(|content| !content.is_empty())
    };
    tokio::time::timeout(Duration::from_millis(300), query)
        .await
        .ok()?
}

/// How many blocks of one field are read.
const MAX_BLOCKS: usize = 300;
/// The object character: a child block, link or image stands here.
const CHILD: char = '\u{FFFC}';

/// The text of a field with that of its child blocks, as rich-text editors keep
/// each line in a block of its own. Never includes protected children.
fn nested_text<'a>(
    conn: &'a Connection,
    obj: &'a Object,
    left: &'a std::sync::atomic::AtomicUsize,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = CuaResult<String>> + Send + 'a>> {
    use std::sync::atomic::Ordering::Relaxed;
    Box::pin(async move {
        let text = proxy(conn, obj, "org.a11y.atspi.Text").await?;
        let own: String = text.call("GetText", &(0i32, -1i32)).await.map_err(axerr)?;
        if !own.contains(CHILD) {
            return Ok(own);
        }
        let acc = proxy(conn, obj, ACCESSIBLE).await?;
        let children: Vec<Object> = acc.call("GetChildren", &()).await.map_err(axerr)?;
        let mut blocks = Vec::new();
        for child in children {
            // Children are read one after another, so this needs no single step.
            if left.load(Relaxed) == 0 {
                return Err(CuaError::Unsupported("the field has too many blocks".into()));
            }
            left.fetch_sub(1, Relaxed);
            let role: u32 = proxy(conn, &child, ACCESSIBLE)
                .await?
                .call("GetRole", &())
                .await
                .map_err(axerr)?;
            match role_name(role) {
                // Already part of the text around it.
                "static" => {}
                "password text" => blocks.push((false, String::new())),
                role => {
                    let inner = nested_text(conn, &child, left).await.unwrap_or_default();
                    blocks.push((role != "link", inner));
                }
            }
        }
        Ok(join_blocks(&own, blocks))
    })
}

/// Puts each child's text where its object character is, a block on its own line.
fn join_blocks(own: &str, blocks: Vec<(bool, String)>) -> String {
    let (mut out, mut blocks) = (String::new(), blocks.into_iter());
    let mut ended = false;
    for c in own.chars() {
        let (block, text) = match c {
            CHILD => blocks.next().unwrap_or_default(),
            c => (false, c.to_string()),
        };
        if (block || ended) && !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&text);
        ended = block;
    }
    out
}

/// The words, without the line breaks and marks that editors add on their own.
fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '\u{200B}' | '\u{FEFF}' | CHILD))
        .filter(|word| !word.is_empty())
        .collect()
}

pub(super) fn is_blank(text: &str) -> bool {
    words(text).is_empty()
}

pub(super) fn same_words(a: &str, b: &str) -> bool {
    words(a) == words(b)
}

struct Walk {
    nodes: Vec<ElementNode>,
    truncated: bool,
    /// Controls were destroyed during the walk and are left out.
    changed: bool,
}

/// Walk for an observation. When controls vanished, what replaced them may be
/// missing too, so look once more unless the first walk was already slow.
async fn observe(
    bus: &Registry,
    win: &X11WindowInfo,
    max_nodes: usize,
    max_depth: usize,
    mut details: Option<&mut Vec<structured::Details>>,
) -> CuaResult<(Vec<ElementNode>, bool)> {
    let start = std::time::Instant::now();
    let mut tree = walk(bus, win, max_nodes, max_depth, true, details.as_deref_mut()).await?;
    if tree.changed && start.elapsed() < Duration::from_secs(3) {
        if let Some(details) = details.as_deref_mut() {
            details.clear();
        }
        tree = walk(bus, win, max_nodes, max_depth, true, details).await?;
    }
    // A second walk may still have lost controls. Do not certify a negative
    // search result from a tree that changed during the final read.
    Ok((tree.nodes, tree.truncated || tree.changed))
}

async fn walk(
    bus: &Registry,
    win: &X11WindowInfo,
    max_nodes: usize,
    max_depth: usize,
    collect_actions: bool,
    details: Option<&mut Vec<structured::Details>>,
) -> CuaResult<Walk> {
    let root = window_root(bus, win).await?;
    walk_from(
        bus,
        win.summary.bounds,
        root,
        max_nodes,
        max_depth,
        collect_actions,
        details,
    )
    .await
}

async fn walk_from(
    bus: &Registry,
    bounds: Rect,
    root: Object,
    max_nodes: usize,
    max_depth: usize,
    collect_actions: bool,
    mut details: Option<&mut Vec<structured::Details>>,
) -> CuaResult<Walk> {
    let conn = &bus.conn;
    let mut stack = vec![(root, 0, None)];
    let mut nodes: Vec<ElementNode> = Vec::new();
    let mut probes: JoinSet<(usize, Vec<String>)> = JoinSet::new();
    let mut seen = HashSet::new();
    let mut truncated = false;
    let mut changed = false;
    let mut numeric_roles = false;
    while let Some((obj, depth, parent)) = stack.pop() {
        if nodes.len() >= max_nodes {
            truncated = true;
            break;
        }
        if !seen.insert(obj.clone()) {
            truncated = true;
            continue;
        }
        let acc = proxy(conn, &obj, ACCESSIBLE).await?;
        // Read the role alongside the other independent properties. AccessKit
        // needs numeric roles, so remember its first UnknownMethod response.
        let read_role = async {
            if !numeric_roles {
                match acc.call::<_, _, String>("GetRoleName", &()).await {
                    Ok(name) => return Ok(name),
                    Err(zbus::Error::MethodError(name, ..))
                        if name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod" =>
                    {
                        numeric_roles = true;
                    }
                    Err(error) => return Err(control_err(error)),
                }
            }
            Ok(role_name(acc.call("GetRole", &()).await.map_err(control_err)?).into())
        };
        let base = async {
            let (role, name, state, rect, children) = tokio::join!(
                read_role,
                acc.get_property::<String>("Name"),
                acc.call::<_, _, Vec<u32>>("GetState", &()),
                extents(conn, &obj),
                acc.call::<_, _, Vec<Object>>("GetChildren", &()),
            );
            Ok((
                role?,
                name.map_err(control_err)?,
                state.map_err(control_err)?,
                rect,
                children.map_err(control_err)?,
            ))
        };
        let (role, name, state, rect, children) = match base.await {
            // Without its window there is nothing left to describe.
            Err(CuaError::StaleElement(_)) if depth > 0 => {
                changed = true;
                continue;
            }
            base => base?,
        };
        let flags = state.first().copied().unwrap_or_default();
        let frame = rect
            .map(|r| Rect {
                x: r.x.saturating_sub(bounds.x),
                y: r.y.saturating_sub(bounds.y),
                ..r
            })
            .unwrap_or_default();
        // Plain input feedback must protect descendants just like structured AX.
        let protected_parent = parent.is_some_and(|i: usize| nodes[i].is_password);
        let is_password = role.eq_ignore_ascii_case("password text") || protected_parent;
        let editable = flags & (1 << 7) != 0;
        let mut names = Vec::new();
        let value = if let Some(extra) = details.as_deref_mut() {
            let mut info = structured::Details::new(parent, &state);
            let value = if is_password {
                None
            } else {
                match info.read(conn, &obj, &acc, &role, editable).await {
                    Err(CuaError::StaleElement(_)) if depth > 0 => {
                        changed = true;
                        continue;
                    }
                    read => {
                        let (value, actions) = read?;
                        names = actions;
                        value
                    }
                }
            };
            extra.push(info);
            value
        } else if collect_actions && !is_password && (editable || role == "terminal") {
            text_content(conn, &obj).await
        } else {
            None
        };
        nodes.push(ElementNode {
            index: nodes.len(),
            depth,
            is_password,
            role,
            name: if protected_parent {
                String::new()
            } else {
                name
            },
            value,
            automation_id: String::new(),
            runtime_id: format!("{}|{}:{}", conn.server_guid().as_str(), obj.0, obj.1),
            frame,
            actions: names,
            // AT-SPI StateType: EDITABLE, ENABLED, FOCUSED, SENSITIVE.
            editable,
            enabled: flags & (1 << 8) != 0 && flags & (1 << 24) != 0,
            focused: flags & (1 << 12) != 0,
        });
        // Overlap optional probes with the rest of the tree walk, but only for a
        // node that is in the list. Never queue unbounded work behind an
        // unresponsive Action implementation.
        if collect_actions && details.is_none() {
            while let Some(result) = probes.try_join_next() {
                if let Ok((index, names)) = result {
                    nodes[index].actions = names;
                }
            }
            if probes.len() >= 16 {
                if let Some(Ok((index, names))) = probes.join_next().await {
                    nodes[index].actions = names;
                }
            }
            let (conn, obj, index) = (conn.clone(), obj.clone(), nodes.len() - 1);
            probes.spawn(async move { (index, action_names(&conn, &obj).await) });
        }
        if depth >= max_depth {
            truncated |= !children.is_empty();
            continue;
        }
        let listed = children.len();
        let mut children = children;
        // A program lists a child it cannot describe as the null object, for
        // example rows without accessibility data. There is nothing to read.
        children.retain(|child| child.1.as_str() != NULL_PATH);
        if let Some(info) = details.as_deref_mut().and_then(|all| all.last_mut()) {
            info.undescribed = listed - children.len();
        }
        for child in children.into_iter().rev() {
            if child.0 == obj.0 {
                stack.push((child, depth + 1, Some(nodes.len() - 1)));
            } else {
                truncated = true;
            }
        }
    }
    if nodes.len() <= 1 && !truncated {
        return Err(CuaError::Unsupported(
            "matched window exposes no controls".into(),
        ));
    }
    while let Some(result) = probes.join_next().await {
        if let Ok((index, names)) = result {
            nodes[index].actions = names;
        }
    }
    Ok(Walk {
        nodes,
        truncated,
        changed,
    })
}

pub(super) async fn walk_atspi_app(
    win: &X11WindowInfo,
    x11: Option<&str>,
    max_nodes: usize,
    max_depth: usize,
) -> CuaResult<(Vec<ElementNode>, bool)> {
    read_target(win, x11, max_nodes, max_depth)
        .await
        .map_err(|(_, err)| err)
}

/// Report the stage that failed, rather than inferring target readiness from
/// another process on the same desktop or parsing a translated error string.
pub(super) async fn read_target(
    win: &X11WindowInfo,
    x11: Option<&str>,
    max_nodes: usize,
    max_depth: usize,
) -> Result<(Vec<ElementNode>, bool), (&'static str, CuaError)> {
    let bus = registry(x11, |pid| pid == win.summary.pid)
        .await
        .map_err(|e| ("bus_unavailable", e))?;
    let registered = bus.apps.iter().any(|(pid, _)| *pid == win.summary.pid);
    observe(&bus, win, max_nodes, max_depth, None)
        .await
        .map_err(|err| {
            let reason = match err {
                _ if !registered => "target_not_registered",
                CuaError::Unsupported(_) => "no_controls",
                CuaError::StaleElement(_) => "window_changed",
                CuaError::NotFound(_) => "window_not_matched",
                _ => "ax_unavailable",
            };
            (reason, err)
        })
}

pub(super) async fn structured_tree(
    win: &X11WindowInfo,
    x11: Option<&str>,
    req: &ObserveRequest,
    out: &mut Vec<serde_json::Value>,
) -> CuaResult<(Vec<ElementNode>, bool)> {
    let bus = registry(x11, |pid| pid == win.summary.pid).await?;
    let mut details = Vec::new();
    let (nodes, truncated) = observe(
        &bus,
        win,
        req.effective_max_nodes(),
        req.max_tree_depth,
        Some(&mut details),
    )
    .await?;
    out.extend(
        nodes
            .iter()
            .zip(details)
            .map(|(node, info)| info.public(node, req.text_limit)),
    );
    Ok((nodes, truncated))
}

pub(super) struct Target {
    conn: Connection,
    obj: Object,
    root: Object,
    editable: bool,
}

fn bound_object(runtime_id: &str, guid: &str) -> CuaResult<Object> {
    // A unique name like :1.42 and its object paths may recur on another bus.
    let (_, object) = runtime_id
        .split_once('|')
        .filter(|(id, _)| *id == guid)
        .ok_or_else(|| CuaError::StaleElement("AT-SPI2 bus changed; refresh AX".into()))?;
    let (name, path) = object
        .rsplit_once(':')
        .ok_or_else(|| axerr("invalid AX runtime ID"))?;
    Ok((name.into(), OwnedObjectPath::try_from(path).map_err(axerr)?))
}

pub(super) async fn verify(
    win: &X11WindowInfo,
    x11: Option<&str>,
    target: &ElementIdentity,
) -> CuaResult<Target> {
    rebind(win, x11, target, false).await
}

/// The same live object, still in this window. Typing into a field may move or
/// rename it, or add controls before it, so its place and name do not count.
pub(super) async fn verify_object(
    win: &X11WindowInfo,
    x11: Option<&str>,
    target: &ElementIdentity,
) -> CuaResult<Target> {
    rebind(win, x11, target, true).await
}

async fn rebind(
    win: &X11WindowInfo,
    x11: Option<&str>,
    target: &ElementIdentity,
    may_move: bool,
) -> CuaResult<Target> {
    let bus = tokio::time::timeout(
        Duration::from_secs(3),
        registry(x11, |pid| pid == win.summary.pid),
    )
    .await
    .map_err(|_| axerr("registry timed out"))??;
    let obj = bound_object(&target.runtime_id, bus.conn.server_guid().as_str())?;
    // Re-resolve on the same bus used for delivery. A cached object path alone
    // is not evidence that the control still belongs to this window.
    let nodes = walk(
        &bus,
        win,
        if may_move { crate::DEFAULT_MAX_TREE_NODES } else { target.index + 1 },
        crate::DEFAULT_MAX_TREE_DEPTH,
        false,
        None,
    )
    .await?
    .nodes;
    let node = if may_move {
        nodes.iter().find(|n| {
            n.runtime_id == target.runtime_id
                && n.role == target.role
                && n.is_password == target.is_password
        })
    } else {
        nodes.get(target.index).filter(|n| n.identity() == *target)
    };
    let node = node
        .filter(|n| n.enabled)
        .ok_or_else(|| {
            CuaError::StaleElement("AT-SPI2 element changed or disabled; refresh AX".into())
        })?;
    Ok(Target {
        root: bound_object(&nodes[0].runtime_id, bus.conn.server_guid().as_str())?,
        conn: bus.conn,
        obj,
        editable: node.editable,
    })
}

fn paste_state(state: &[u32]) -> bool {
    // Editable, enabled, focused, sensitive, showing and visible. Reject busy,
    // defunct, stale and read-only (state 43 is in the second word).
    const REQUIRED: u32 = (1 << 7) | (1 << 8) | (1 << 12) | (1 << 24) | (1 << 25) | (1 << 30);
    const UNSAFE: u32 = (1 << 3) | (1 << 6) | (1 << 27);
    matches!(state, [low, high, ..] if low & (REQUIRED | UNSAFE) == REQUIRED && high & (1 << 11) == 0)
}

impl Target {
    /// Still the focused field of the kind that was filled. Chrome does not mark
    /// its frame active, so the caller checks the window's focus through X11.
    pub(super) async fn focused_field(&self, visible: bool) -> CuaResult<bool> {
        let acc = proxy(&self.conn, &self.obj, ACCESSIBLE).await?;
        let role: u32 = acc.call("GetRole", &()).await.map_err(axerr)?;
        let state: Vec<u32> = acc.call("GetState", &()).await.map_err(axerr)?;
        Ok((role_name(role) == "password text") != visible && paste_state(&state))
    }

    /// Recheck the same live objects before each conversion. A popup can own
    /// AT-SPI focus even while X11 still reports the main window as active.
    async fn focused_entry(&self) -> CuaResult<bool> {
        let frame = proxy(&self.conn, &self.root, ACCESSIBLE).await?;
        let root: Vec<u32> = frame.call("GetState", &()).await.map_err(axerr)?;
        let acc = proxy(&self.conn, &self.obj, ACCESSIBLE).await?;
        let state: Vec<u32> = acc.call("GetState", &()).await.map_err(axerr)?;
        let role: u32 = acc.call("GetRole", &()).await.map_err(axerr)?;
        // Chrome never marks its frame active. Its callers check the window's
        // focus through X11, and the entry itself must have the focus below.
        if !root.first().is_some_and(|flags| flags & (1 << 1) != 0) && !self.in_chromium().await? {
            return Err(CuaError::SafetyDenied(
                "text input requires focus on the active AT-SPI2 frame".into(),
            ));
        }
        if !self.editable || !paste_state(&state) || !matches!(role_name(role), "entry" | "text") {
            return Err(CuaError::SafetyDenied(
                "text input requires a focused editable entry".into(),
            ));
        }
        let interfaces: Vec<String> = acc.call("GetInterfaces", &()).await.map_err(axerr)?;
        Ok(interfaces.iter().any(|s| s == EDITABLE_TEXT))
    }

    async fn in_chromium(&self) -> CuaResult<bool> {
        let acc = proxy(&self.conn, &self.obj, ACCESSIBLE).await?;
        let (app,): (Object,) = acc.call("GetApplication", &()).await.map_err(axerr)?;
        Ok(app.0 == self.obj.0
            && proxy(&self.conn, &app, "org.a11y.atspi.Application")
                .await?
                .get_property::<String>("ToolkitName")
                .await
                .map_err(axerr)?
                == "Chromium")
    }

    pub(super) async fn paste_value(&self) -> CuaResult<String> {
        if self.focused_entry().await? {
            return Err(CuaError::Unsupported(
                "use setValue for EditableText".into(),
            ));
        }
        self.read().await
    }

    pub(super) async fn check_drop_point(&self, bounds: Rect, point: (i32, i32)) -> CuaResult<()> {
        // A different web element can cover the editor without moving it or
        // changing AX focus. Require a hit from the top-level frame on the
        // entry or on a block inside it, as rich-text editors have.
        let frame = proxy(&self.conn, &self.root, "org.a11y.atspi.Component").await?;
        let (x, y) = point;
        let (mut hit,): (Object,) = frame
            .call("GetAccessibleAtPoint", &(x, y, 0u32))
            .await
            .map_err(axerr)?;
        for _ in 0..24 {
            if hit == self.obj || hit == self.root || hit.0 != self.obj.0 {
                break;
            }
            let inner = proxy(&self.conn, &hit, ACCESSIBLE).await?;
            hit = inner.get_property("Parent").await.map_err(axerr)?;
        }
        if hit != self.obj {
            return Err(CuaError::SafetyDenied(
                "drop point does not hit the focused entry".into(),
            ));
        }
        if extents(&self.conn, &self.obj).await? != bounds || !is_blank(&self.paste_value().await?)
        {
            return Err(CuaError::SafetyDenied(
                "entry moved or changed before drop".into(),
            ));
        }
        Ok(())
    }

    /// False means Chromium lacks EditableText; never switch after a write.
    pub(super) async fn insert_if_supported(
        &self,
        value: &str,
        check_window: impl FnOnce() -> CuaResult<()>,
    ) -> CuaResult<bool> {
        let direct = self.focused_entry().await?;
        if !is_blank(&self.read().await?) {
            return Err(CuaError::SafetyDenied(
                "insert requires an empty entry".into(),
            ));
        }
        if !direct {
            if !self.in_chromium().await? {
                return Err(CuaError::Unsupported("text drop requires Chromium".into()));
            }
            return Ok(false);
        }
        let editable = proxy(&self.conn, &self.obj, EDITABLE_TEXT).await?;
        check_window()?;
        let inserted: bool = editable
            .call("InsertText", &(0i32, value, value.len() as i32))
            .await
            .map_err(|e| CuaError::UncertainDelivery(e.to_string()))?;
        if !inserted
            || !matches!(self.focused_entry().await, Ok(true))
            || self.read().await.as_deref().ok() != Some(value)
        {
            return Err(CuaError::UncertainDelivery(
                "could not verify insertion; inspect the entry, do not repeat".into(),
            ));
        }
        Ok(true)
    }

    /// Whether the control becomes the focused one within a moment.
    async fn takes_focus(&self) -> bool {
        let Ok(acc) = proxy(&self.conn, &self.obj, ACCESSIBLE).await else {
            return false;
        };
        for _ in 0..8 {
            let state: Result<Vec<u32>, _> = acc.call("GetState", &()).await;
            if state.is_ok_and(|s| s.first().is_some_and(|low| low & (1 << 12) != 0)) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        false
    }

    pub async fn invoke(&self, action: Option<&str>) -> CuaResult<ActionOutcome> {
        let act = proxy(&self.conn, &self.obj, ACTION).await?;
        let available = actions(&act).await?;
        let (index, name) = select_action(&available, action)?;
        let ok: bool = act
            .call("DoAction", &(*index,))
            .await
            .map_err(|e| CuaError::UncertainDelivery(e.to_string()))?;
        if !ok {
            return Err(axerr("DoAction returned false"));
        }
        // A pointer click puts the keyboard into a text field; the action alone
        // does not in every toolkit (egui ignores it). Optional interface. In
        // Chrome it also raises the window, and the action is enough there.
        if self.editable && action.is_none() && !self.takes_focus().await {
            if let Ok(component) = proxy(&self.conn, &self.obj, "org.a11y.atspi.Component").await {
                let _: Result<bool, _> = component.call("GrabFocus", &()).await;
            }
        }
        Ok(delivered(&format!("invoked AT-SPI2 action {name}")))
    }

    pub async fn set_value(&self, value: &str) -> CuaResult<ActionOutcome> {
        if !self.editable {
            return Err(CuaError::InvalidArgument(
                "AT-SPI2 target is not editable".into(),
            ));
        }
        // EDITABLE describes user interaction. Chrome may expose that state
        // and Text for reading, but not the programmatic write interface.
        let acc = proxy(&self.conn, &self.obj, ACCESSIBLE).await?;
        let interfaces: Vec<String> = acc.call("GetInterfaces", &()).await.map_err(axerr)?;
        if !interfaces.iter().any(|name| name == EDITABLE_TEXT) {
            return Err(CuaError::Unsupported(
                "AT-SPI2 target lacks EditableText; no keyboard fallback".into(),
            ));
        }
        let editable = proxy(&self.conn, &self.obj, EDITABLE_TEXT).await?;
        let ok: bool = editable
            .call("SetTextContents", &(value,))
            .await
            .map_err(|e| CuaError::UncertainDelivery(e.to_string()))?;
        if !ok {
            return Err(axerr("SetTextContents returned false"));
        }
        Ok(delivered("set AT-SPI2 editable text"))
    }

    pub async fn read(&self) -> CuaResult<String> {
        nested_text(&self.conn, &self.obj, &MAX_BLOCKS.into()).await
    }
}

#[cfg(test)]
mod vanish_tests;

#[cfg(test)]
mod tests {
    use super::{bound_object, local_address, role_name, select_action, CuaError};

    #[test]
    fn a_page_state_in_the_accessible_title_is_the_same_window() {
        let shown = "file:///~1/ - Google Chrome";
        assert!(super::annotated("file:///~1/ - Network error - Google Chrome", shown));
        for other in [
            shown,
            "file:///~1/ -  - Google Chrome",
            "file:///~2/ - Network error - Google Chrome",
            "file:///~1/ - Network error - Chromium",
            "file:///~1/x - Google Chrome",
        ] {
            assert!(!super::annotated(other, shown), "{other}");
        }
        assert!(!super::annotated("Untitled - x - y", "Untitled"));
    }

    #[test]
    fn rich_editors_read_as_lines_and_compare_by_words() {
        use super::{is_blank, join_blocks, same_words};
        let block = |text: &str| (true, text.to_string());
        assert_eq!(join_blocks("one\u{FFFC}", vec![block("two")]), "one\ntwo");
        let link = vec![(false, "here".to_string())];
        assert_eq!(join_blocks("see \u{FFFC}!", link), "see here!");
        let lines = join_blocks("\u{FFFC}\u{FFFC}", vec![block("a b"), block("c")]);
        assert_eq!(lines, "a b\nc");
        assert!(same_words(&lines, "a\u{a0}b\n\nc") && !same_words(&lines, "a bc"));
        assert!(is_blank("\n") && is_blank("\u{FEFF}\u{FFFC}") && !is_blank("\u{FFFC}x"));
    }

    #[test]
    fn paste_requires_live_focused_writable_state() {
        let flags = [7, 8, 12, 24, 25, 30].iter().fold(0, |n, i| n | (1 << i));
        assert!(super::paste_state(&[flags, 0]));
        for bit in [3, 6, 7, 8, 12, 24, 25, 27, 30] {
            assert!(!super::paste_state(&[flags ^ (1 << bit), 0]));
        }
        assert!(!super::paste_state(&[flags, 1 << 11]));
        assert!(!super::paste_state(&[flags]));
    }

    #[test]
    fn only_single_local_bus_addresses_are_accepted() {
        for valid in [
            "unix:path=/run/user/1000/at-spi/bus",
            "unix:abstract=/tmp/dbus-abc,guid=0123456789abcdef0123456789abcdef",
        ] {
            assert!(local_address(valid).is_ok(), "{valid}");
        }
        for invalid in [
            "",
            "tcp:host=localhost,port=1",
            "unixexec:path=/bin/false",
            "unix:path=relative",
            "unix:abstract=",
            "unix:dir=/tmp",
            "unix:path=/a;unix:path=/b",
            "unix:path=/a,path=/b",
            "unix:path=/a,abstract=b",
            "unix:path=/a,guid=bad",
            "unix:path=/a\0b",
        ] {
            assert!(local_address(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn element_identity_is_bound_to_the_observed_bus() {
        let object = ":1.42:/org/a11y/atspi/accessible/5";
        let id = format!("first|{object}");
        let (owner, path) = bound_object(&id, "first").unwrap();
        assert_eq!(owner, ":1.42");
        assert_eq!(path.as_str(), "/org/a11y/atspi/accessible/5");
        for stale in [id.as_str(), object] {
            assert!(matches!(
                bound_object(stale, "second"),
                Err(CuaError::StaleElement(_))
            ));
        }
    }

    #[test]
    fn numeric_roles_have_the_standard_names() {
        assert_eq!(role_name(0), "invalid");
        assert_eq!(role_name(40), "password text");
        assert_eq!(role_name(43), "push button");
        assert_eq!(role_name(60), "terminal");
        assert_eq!(role_name(129), "push button menu");
        assert_eq!(role_name(999), "unknown");
    }

    #[test]
    fn missing_primary_never_promotes_another_action() {
        let actions = [(1, "showContextMenu".into())];
        assert!(select_action(&[], None).is_err());
        assert!(select_action(&actions, None).is_err());
        assert!(select_action(&actions, Some("press")).is_err());
        assert_eq!(
            select_action(&actions, Some("showContextMenu")).unwrap().0,
            1
        );
    }

    #[test]
    fn ambiguous_named_action_is_not_inferred_from_order() {
        let actions = [(0, "press".into()), (2, "Press".into())];
        assert_eq!(select_action(&actions, None).unwrap().0, 0);
        assert!(select_action(&actions, Some("press")).is_err());
    }
}
