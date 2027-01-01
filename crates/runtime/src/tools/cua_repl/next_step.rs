//! What a page asks for after a Vault value was submitted: its title, headings
//! and field names. Never what a field holds, and never the filled value.
use deepseek_code_computer_use::platform::linux::{
    fill_secure_field_with_submit, LinuxBackend, SecretText, SecureFill, SecureTarget,
};
use deepseek_code_computer_use::{CuaResult, CuaSession};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

const WAIT: Duration = Duration::from_secs(5);
const STILL: Duration = Duration::from_millis(700);
const MAX_LINES: usize = 30;
const MAX_NAME: usize = 120;
const HIDDEN: &str = "[text with the filled value left out]";

/// Fills like `fill_secure_field_with_submit`. Once Enter was sent, also says
/// what the window shows next.
pub async fn fill_and_report(
    target: SecureTarget,
    visible: bool,
    submit: bool,
    resolve: impl Fn() -> Option<SecretText>,
) -> CuaResult<(SecureFill, Option<String>)> {
    // Its own session: nothing read here reaches the script's variables.
    let window = submit
        .then(|| LinuxBackend::for_display(target.display()?).ok())
        .flatten()
        .map(|backend| {
            let args = json!({
                "app": target.pid().to_string(), "window_id": target.window_id(),
                "structured": true, "include_ax": true, "include_screenshot": false,
                "disable_diffing": true, "max_tree_nodes": 5000, "text_limit": "max",
                "ax_timeout_ms": 3000
            });
            (CuaSession::new(Arc::new(backend)), args)
        });
    let before = match &window {
        Some((session, args)) => read(session, args).await,
        None => None,
    };
    let done = fill_secure_field_with_submit(target, visible, submit, &resolve).await?;
    if done != SecureFill::EnterSent {
        return Ok((done, None));
    }
    let (Some((session, args)), Some(value)) = (&window, resolve()) else {
        return Ok((done, None));
    };
    let start = Instant::now();
    let mut last: Option<(Vec<String>, Instant)> = None;
    while start.elapsed() < WAIT {
        if let Some(now) = read(session, args).await {
            let same = last.as_ref().filter(|(lines, _)| *lines == now);
            let since = same.map_or_else(Instant::now, |(_, since)| *since);
            let settled = since.elapsed() >= STILL && before.as_ref() != Some(&now);
            last = Some((now, since));
            if settled {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let report = last.map(|(lines, _)| {
        let changed = before.as_ref() != Some(&lines);
        report(&lines, changed, &value)
    });
    Ok((done, report))
}

/// `None` while the page loads or cannot be read in full.
async fn read(session: &CuaSession, args: &Value) -> Option<Vec<String>> {
    let tree = session.dispatch_tool("get_app_state", args).await.ok()?.value;
    lines(&tree)
}

fn plain(text: &Value) -> String {
    let words: Vec<_> = text.as_str().unwrap_or("").split_whitespace().collect();
    words.join(" ")
}

fn lines(tree: &Value) -> Option<Vec<String>> {
    let nodes = tree["nodes"].as_array()?;
    let has = |node: &Value, state: &str| {
        let states = node["states"].as_array();
        states.is_some_and(|all| all.iter().any(|s| s == state))
    };
    let shown = |node: &Value| {
        !node["states"].is_array()
            || has(node, "visible") && !has(node, "defunct") && !has(node, "stale")
    };
    let parents = |node: &Value| {
        let up = |at: &Value| at["parent"].as_u64().and_then(|i| nodes.get(i as usize));
        std::iter::successors(up(node), move |at| up(at)).take(nodes.len())
    };
    // Frames of other sites are documents inside the page's document.
    let page = nodes
        .iter()
        .filter(|n| n["role"] == "document web" && (!n["states"].is_array() || has(n, "showing")))
        .min_by_key(|n| n["depth"].as_u64());
    if page.is_some_and(|page| has(page, "busy")) {
        return None;
    }
    let mut lines = vec![format!("Title: {}", plain(&tree["window_title"]))];
    for node in nodes.iter().filter(|n| shown(n)) {
        if page.is_some_and(|page| !parents(node).any(|up| up["index"] == page["index"])) {
            continue;
        }
        let role = node["role"].as_str().unwrap_or("");
        let mut name = plain(&node["name"]);
        match role {
            // Inside an editor a heading is what someone typed.
            "heading"
                if !name.is_empty()
                    && !has(node, "editable")
                    && !parents(node).any(|up| has(up, "editable")) =>
            {
                lines.push(format!("Heading: {name}"))
            }
            "entry" | "password text" | "combo box" | "spin button" | "check box"
            | "radio button" => {
                // Some programs name a field after what it holds.
                if name == plain(&node["text"]) {
                    name.clear();
                }
                lines.push(format!("Field: {role} {name}").trim_end().to_owned());
            }
            _ => {}
        }
    }
    Some(lines)
}

fn report(lines: &[String], changed: bool, value: &str) -> String {
    let wanted = value.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let mut out = vec![if changed {
        "The window now shows (title, headings and field names only):".to_owned()
    } else {
        format!(
            "Title, headings and field names have not changed after {} s:",
            WAIT.as_secs()
        )
    }];
    out.extend(lines.iter().take(MAX_LINES).map(|line| {
        let (kind, text) = line.split_once(": ").unwrap_or(("", line));
        // Left out whole: what stands around the value may be part of it.
        if text.to_lowercase().contains(&wanted) {
            return format!("{kind}: {HIDDEN}");
        }
        match text.char_indices().nth(MAX_NAME) {
            Some((end, _)) => format!("{kind}: {}…", &text[..end]),
            None => format!("{kind}: {text}"),
        }
    }));
    if lines.len() > MAX_LINES {
        out.push(format!("… {} more", lines.len() - MAX_LINES));
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Value {
        let shown = json!(["visible", "showing"]);
        let typed = json!(["visible", "showing", "editable"]);
        json!({"window_title": "Sign in\n - Chrome", "nodes": [
            {"index": 0, "depth": 0, "role": "frame", "name": "w", "states": shown},
            {"index": 1, "depth": 1, "parent": 0, "role": "entry", "name": "Address", "text": "https://a.example/?t=1", "states": typed},
            {"index": 2, "depth": 1, "parent": 0, "role": "document web", "name": "Sign in", "states": shown},
            {"index": 3, "depth": 2, "parent": 2, "role": "heading", "name": "Hi  Me@B.example", "states": shown},
            {"index": 4, "depth": 2, "parent": 2, "role": "entry", "name": "Code", "text": "123456", "states": typed},
            {"index": 5, "depth": 2, "parent": 2, "role": "entry", "name": "held text", "text": "held text", "states": typed},
            {"index": 6, "depth": 2, "parent": 2, "role": "password text", "name": "Password", "text": "dots", "states": typed},
            {"index": 7, "depth": 2, "parent": 2, "role": "static", "name": "Balance 42", "states": shown},
            {"index": 8, "depth": 2, "parent": 2, "role": "heading", "name": "Later step", "states": ["showing"]},
            {"index": 9, "depth": 3, "parent": 4, "role": "heading", "name": "typed heading", "states": shown},
        ]})
    }

    #[test]
    fn only_title_headings_and_field_names_are_told() {
        let mut page = page();
        let found = lines(&page).unwrap();
        let wanted = [
            "Title: Sign in - Chrome",
            "Heading: Hi Me@B.example",
            "Field: entry Code",
            "Field: entry",
            "Field: password text Password",
        ];
        assert_eq!(found, wanted);
        page["nodes"][2]["states"] = json!(["visible", "showing", "busy"]);
        assert!(lines(&page).is_none());
    }

    #[test]
    fn the_filled_value_is_left_out_of_every_line() {
        let found = lines(&page()).unwrap();
        let text = report(&found, true, "me@b.example");
        assert!(!text.to_lowercase().contains("me@b"), "{text}");
        assert!(text.contains(&format!("Heading: {HIDDEN}")), "{text}");
        assert!(text.contains("Field: entry Code"), "{text}");
        // A cut must not leave the first part of the value behind.
        let long = vec![format!("Title: {}Secret-Value", "x".repeat(MAX_NAME - 4))];
        assert!(!report(&long, true, "Secret-Value").contains("Secr"));
        let many: Vec<_> = (0..40).map(|i| format!("Heading: {i}")).collect();
        let text = report(&many, false, "other");
        assert!(text.contains("have not changed") && text.ends_with("… 10 more"), "{text}");
    }
}
