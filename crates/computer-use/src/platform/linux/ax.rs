use super::{delivered, X11WindowInfo};
use crate::contract::{ActionOutcome, CuaError, CuaResult, ElementIdentity, ElementNode, Rect};
use std::collections::HashSet;
use std::time::Duration;
use tokio::task::JoinSet;
use zbus::{proxy::CacheProperties, zvariant::OwnedObjectPath, Connection, Proxy};

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const ACTION: &str = "org.a11y.atspi.Action";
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
    ROLE_NAMES.split(", ").nth(role as usize).unwrap_or("unknown")
}

fn axerr(e: impl std::fmt::Display) -> CuaError {
    CuaError::Platform(format!("AT-SPI2: {e}"))
}

async fn connect_atspi_bus() -> CuaResult<Connection> {
    let session = Connection::session().await.map_err(axerr)?;
    let bus = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
        .await
        .map_err(axerr)?;
    let addr: String = bus.call("GetAddress", &()).await.map_err(axerr)?;
    if !addr.starts_with("unix:") {
        return Err(axerr("expected local accessibility bus"));
    }
    zbus::connection::Builder::address(addr.as_str())
        .map_err(axerr)?
        .build()
        .await
        .map_err(axerr)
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

pub(super) async fn registered(wins: &[X11WindowInfo]) -> CuaResult<bool> {
    let conn = connect_atspi_bus().await?;
    Ok(applications(&conn)
        .await?
        .iter()
        .any(|(pid, _)| wins.iter().any(|w| w.summary.pid == *pid)))
}

async fn extents(conn: &Connection, obj: &Object) -> CuaResult<Rect> {
    let component = proxy(conn, obj, "org.a11y.atspi.Component").await?;
    // One (iiii) struct in screen coordinates (ATSPI_COORD_TYPE_SCREEN = 0).
    let ((x, y, width, height),): ((i32, i32, i32, i32),) = component
        .call("GetExtents", &(0u32,))
        .await
        .map_err(axerr)?;
    Ok(Rect {
        x,
        y,
        width,
        height,
    })
}

async fn window_root(conn: &Connection, win: &X11WindowInfo) -> CuaResult<Object> {
    let s = &win.summary;
    if win.ambiguous_geometry {
        return Err(axerr("indistinguishable X11 windows for this PID"));
    }
    let mut matched = None;
    // AccessKit windows have no name of their own. Their position alone decides,
    // and only while it fits exactly one window.
    let mut unnamed = Vec::new();
    let mut registered = false;
    for (pid, app) in applications(conn).await? {
        if pid != s.pid {
            continue;
        }
        registered = true;
        let acc = proxy(conn, &app, ACCESSIBLE).await?;
        let windows: Vec<Object> = acc.call("GetChildren", &()).await.map_err(axerr)?;
        for window in windows {
            if window.0 != app.0 {
                continue;
            }
            let acc = proxy(conn, &window, ACCESSIBLE).await?;
            let title: String = acc.get_property("Name").await.map_err(axerr)?;
            if title != s.title && !title.is_empty() {
                continue;
            }
            let frame = extents(conn, &window).await?;
            if frame != s.bounds && frame != win.frame {
                continue;
            }
            if title != s.title {
                unnamed.push(window);
                continue;
            }
            if matched.replace(window).is_some() {
                return Err(axerr("multiple matching AT-SPI windows"));
            }
        }
    }
    if matched.is_none() && unnamed.len() == 1 && !win.shared_position {
        matched = unnamed.pop();
    }
    matched.ok_or_else(|| {
        if registered {
            axerr(format!(
                "no unique title and geometry match for PID {} window {}",
                s.pid, s.window_id
            ))
        } else {
            axerr(format!("PID {} is not registered", s.pid))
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

async fn walk(
    conn: &Connection,
    win: &X11WindowInfo,
    max_nodes: usize,
    max_depth: usize,
    collect_actions: bool,
) -> CuaResult<(Vec<ElementNode>, bool)> {
    let root = window_root(conn, win).await?;
    let bounds = win.summary.bounds;
    let mut stack = vec![(root, 0)];
    let mut nodes: Vec<ElementNode> = Vec::new();
    let mut probes: JoinSet<(usize, Vec<String>)> = JoinSet::new();
    let mut seen = HashSet::new();
    let mut truncated = false;
    let mut numeric_roles = false;
    while let Some((obj, depth)) = stack.pop() {
        if nodes.len() >= max_nodes {
            truncated = true;
            break;
        }
        if !seen.insert(obj.clone()) {
            truncated = true;
            continue;
        }
        // Overlap optional probes with the mandatory tree walk. Never queue
        // unbounded work behind an unresponsive Action implementation.
        if collect_actions {
            while let Some(result) = probes.try_join_next() {
                if let Ok((index, names)) = result {
                    nodes[index].actions = names;
                }
            }
            if probes.len() < 16 {
                let (conn, obj, index) = (conn.clone(), obj.clone(), nodes.len());
                probes.spawn(async move { (index, action_names(&conn, &obj).await) });
            }
        }
        let acc = proxy(conn, &obj, ACCESSIBLE).await?;
        let mut role = String::new();
        if !numeric_roles {
            match acc.call("GetRoleName", &()).await {
                Ok(name) => role = name,
                Err(zbus::Error::MethodError(name, ..))
                    if name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod" =>
                {
                    numeric_roles = true;
                }
                Err(error) => return Err(axerr(error)),
            }
        }
        if numeric_roles {
            role = role_name(acc.call("GetRole", &()).await.map_err(axerr)?).into();
        }
        let name: String = acc.get_property("Name").await.map_err(axerr)?;
        let state: Vec<u32> = acc.call("GetState", &()).await.map_err(axerr)?;
        let flags = state.first().copied().unwrap_or_default();
        let frame = extents(conn, &obj)
            .await
            .map(|r| Rect {
                x: r.x.saturating_sub(bounds.x),
                y: r.y.saturating_sub(bounds.y),
                ..r
            })
            .unwrap_or_default();
        let is_password = role.eq_ignore_ascii_case("password text");
        let editable = flags & (1 << 7) != 0;
        let value = if collect_actions && !is_password && (editable || role == "terminal") {
            text_content(conn, &obj).await
        } else {
            None
        };
        nodes.push(ElementNode {
            index: nodes.len(),
            depth,
            is_password,
            role,
            name,
            value,
            automation_id: String::new(),
            runtime_id: format!("{}:{}", obj.0, obj.1),
            frame,
            actions: Vec::new(),
            // AT-SPI StateType: EDITABLE, ENABLED, FOCUSED, SENSITIVE.
            editable,
            enabled: flags & (1 << 8) != 0 && flags & (1 << 24) != 0,
            focused: flags & (1 << 12) != 0,
        });
        let children: Vec<Object> = acc.call("GetChildren", &()).await.map_err(axerr)?;
        if depth >= max_depth {
            truncated |= !children.is_empty();
            continue;
        }
        for child in children.into_iter().rev() {
            if child.0 == obj.0 {
                stack.push((child, depth + 1));
            } else {
                truncated = true;
            }
        }
    }
    if nodes.len() <= 1 && !truncated {
        return Err(axerr("matched window exposes no controls"));
    }
    while let Some(result) = probes.join_next().await {
        if let Ok((index, names)) = result {
            nodes[index].actions = names;
        }
    }
    Ok((nodes, truncated))
}

pub(super) async fn walk_atspi_app(
    win: &X11WindowInfo,
    max_nodes: usize,
    max_depth: usize,
) -> CuaResult<(Vec<ElementNode>, bool)> {
    walk(&connect_atspi_bus().await?, win, max_nodes, max_depth, true).await
}

pub(super) struct Target {
    conn: Connection,
    obj: Object,
    editable: bool,
}

pub(super) async fn verify(win: &X11WindowInfo, target: &ElementIdentity) -> CuaResult<Target> {
    let conn = connect_atspi_bus().await?;
    // Re-resolve on the same bus used for delivery. A cached object path alone
    // is not evidence that the control still belongs to this window.
    let (nodes, _) = walk(
        &conn,
        win,
        target.index + 1,
        crate::DEFAULT_MAX_TREE_DEPTH,
        false,
    )
    .await?;
    let node = nodes
        .get(target.index)
        .filter(|n| n.enabled && n.identity() == *target)
        .ok_or_else(|| {
            CuaError::StaleElement("AT-SPI2 element changed or disabled; refresh AX".into())
        })?;
    // Unique names begin with ':', e.g. :1.42:/org/a11y/atspi/accessible/5.
    let (bus, path) = node
        .runtime_id
        .rsplit_once(':')
        .ok_or_else(|| axerr("invalid AX runtime ID"))?;
    Ok(Target {
        conn,
        obj: (bus.into(), OwnedObjectPath::try_from(path).map_err(axerr)?),
        editable: node.editable,
    })
}

impl Target {
    pub async fn invoke(&self, action: Option<&str>) -> CuaResult<ActionOutcome> {
        let act = proxy(&self.conn, &self.obj, ACTION).await?;
        let available = actions(&act).await?;
        let (index, name) = select_action(&available, action)?;
        // A pointer click puts the keyboard into a text field; the action alone
        // does not in every toolkit (egui ignores it). Optional interface.
        if self.editable && action.is_none() {
            if let Ok(component) = proxy(&self.conn, &self.obj, "org.a11y.atspi.Component").await {
                let _: Result<bool, _> = component.call("GrabFocus", &()).await;
            }
        }
        let ok: bool = act
            .call("DoAction", &(*index,))
            .await
            .map_err(|e| CuaError::UncertainDelivery(e.to_string()))?;
        if !ok {
            return Err(axerr("DoAction returned false"));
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
        const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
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
        let text = proxy(&self.conn, &self.obj, "org.a11y.atspi.Text").await?;
        text.call("GetText", &(0i32, -1i32)).await.map_err(axerr)
    }
}

#[cfg(test)]
mod tests {
    use super::{role_name, select_action};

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
