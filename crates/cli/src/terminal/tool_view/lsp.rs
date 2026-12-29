//! Display LSP calls without exposing the server launch configuration.
use super::{change_view, plain_terminal_text, Line, Value};
use crate::terminal::{display_path, input::editor::clip_cells, progress::single_line};
use std::{collections::HashSet, path::Path};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) fn matches(name: &str) -> bool {
    matches!(name, "LSP" | "lsp")
}

fn clean(text: &str) -> String {
    single_line(&plain_terminal_text(text))
}

fn operation(input: &Value) -> &str {
    input["operation"]
        .as_str()
        .or_else(|| input["action"].as_str())
        .unwrap_or("")
}

fn positioned(op: &str) -> bool {
    !matches!(
        op,
        "symbols" | "document_symbols" | "documentSymbol" | "workspaceSymbol" | "diagnostics"
    )
}

fn path(path: &str, workspace: Option<&Path>) -> String {
    let decoded = reqwest::Url::parse(path)
        .ok()
        .and_then(|url| url.to_file_path().ok());
    let decoded = decoded.as_ref().map(|p| p.to_string_lossy());
    super::printable(&plain_terminal_text(&display_path::label(
        decoded.as_deref().unwrap_or(path),
        workspace,
    )))
}

pub(crate) fn safe_input(input: &Value) -> Value {
    let mut shown = Value::Object(Default::default());
    for key in [
        "operation",
        "action",
        "filePath",
        "path",
        "query",
        "pythonEnv",
    ] {
        if let Some(text) = input[key].as_str() {
            shown[key] = Value::from(plain_terminal_text(text));
        }
    }
    if let Some(raw) = input["raw"].as_bool() {
        shown["raw"] = Value::from(raw);
    }
    if let Some(seconds) = input["timeout_secs"].as_u64() {
        shown["timeout_secs"] = Value::from(seconds);
    }
    if positioned(operation(input)) {
        for key in ["line", "character", "position_base"] {
            if let Some(n) = input[key].as_u64() {
                shown[key] = Value::from(n);
            }
        }
    }
    shown
}

fn location(mut file: String, pos: &Value, one_based: bool) -> String {
    for key in ["line", "character"] {
        let Some(n) = pos[key].as_u64() else { break };
        file.push_str(&format!(":{}", n.saturating_add(u64::from(!one_based))));
    }
    file
}

pub(crate) fn label(input: &Value, workspace: Option<&Path>) -> String {
    let op = operation(input);
    let mut args = vec![clean(op)];
    if let Some(file) = input["filePath"]
        .as_str()
        .or_else(|| input["path"].as_str())
    {
        let file = path(file, workspace);
        let one_based = input["position_base"]
            .as_u64()
            .map_or(input["filePath"].is_string(), |n| n == 1);
        args.push(if positioned(op) {
            location(file, input, one_based)
        } else {
            file
        });
    }
    if let Some(query) = input["query"].as_str().map(clean).filter(|s| !s.is_empty()) {
        args.push(format!("query: {query}"));
    }
    args.retain(|arg| !arg.is_empty());
    if args.is_empty() {
        "LSP".into()
    } else {
        format!("LSP({})", args.join(", "))
    }
}

pub(crate) fn header(line: &Line) -> Option<&str> {
    line.0.windows(2).find_map(|pair| {
        (matches!(pair[0].style, change_view::Style::ToolName)
            && pair[0].text == "LSP"
            && pair[1].text.starts_with('('))
        .then_some(pair[1].text.as_str())
    })
}

// Ordinary LSP errors show just their first line. Keep the known fix on its
// own row so a long path or a narrow terminal cannot push it off the screen.
pub(super) fn install_preview(
    input: &Value,
    output: &str,
    workspace: Option<&Path>,
) -> Option<Vec<Line>> {
    use deepseek_code_core::tools::lsp_servers::RUST_ANALYZER_MISSING;

    let body = output.strip_prefix("Error: ").unwrap_or(output);
    let rest = body.strip_prefix(RUST_ANALYZER_MISSING)?;
    let (cause, fix) = RUST_ANALYZER_MISSING.split_once('\n')?;
    let mut lines = vec![
        change_view::disclosure_header(
            change_view::tool_call(&label(input, workspace), "", true),
            change_view::EXPAND_HINT,
        ),
        change_view::tool_output(&format!("Error: {cause}"), true, true),
        change_view::tool_output(fix, false, true),
    ];
    if let Some(name) = rest
        .strip_prefix("\nToolchain: ")
        .and_then(|s| s.lines().next())
    {
        lines.push(change_view::tool_output(
            &format!("Toolchain: {}", clean(name)),
            false,
            true,
        ));
    }
    Some(lines)
}

// Prefer the file and position over directory components, then the operation.
pub(crate) fn fit(args: &str, width: usize) -> String {
    if args.width() <= width {
        return args.into();
    }
    let body = args.trim_start_matches('(').trim_end_matches(')');
    let (op, rest) = body.split_once(", ").unwrap_or((body, ""));
    let (file, query) = rest.split_once(", query: ").unwrap_or((rest, ""));
    let leaf = file.rsplit(['/', '\\']).next().unwrap_or(file);
    let short = format!("({op}, {leaf})");
    if !leaf.is_empty() && short.width() <= width {
        if !query.is_empty() && short.width() + 4 < width {
            let q = clip_cells(query, width - short.width() - 3);
            let more = if q == query { "" } else { "…" };
            return format!("({op}, {leaf}, {q}{more})");
        }
        return short;
    }
    if !leaf.is_empty() && leaf.width() + 2 <= width {
        let room = width - leaf.width() - 2;
        if room > 3 {
            let prefix = clip_cells(op, room - 2);
            return format!("({prefix}… {leaf})");
        }
        return format!("({leaf})");
    }
    let tail = if leaf.is_empty() { body } else { leaf };
    let mut start = tail.len();
    let mut cells = 3;
    for (i, grapheme) in tail.grapheme_indices(true).rev() {
        cells += grapheme.width();
        if cells > width {
            break;
        }
        start = i;
    }
    clip_cells(&format!("(…{})", &tail[start..]), width).into()
}

fn target(item: &Value) -> &Value {
    ["location", "from", "to"]
        .iter()
        .find_map(|key| item.get(*key))
        .unwrap_or(item)
}

fn uri(item: &Value) -> Option<&str> {
    item["uri"]
        .as_str()
        .or_else(|| item["targetUri"].as_str())
        .or_else(|| item["path"].as_str())
}

fn symbol_count(items: &[Value]) -> usize {
    items.len()
        + items
            .iter()
            .filter_map(|item| item["children"].as_array())
            .map(|children| symbol_count(children))
            .sum::<usize>()
}

pub(crate) fn summary(
    input: &Value,
    output: &str,
    failed: bool,
    workspace: Option<&Path>,
) -> String {
    let parsed = serde_json::from_str::<Value>(output.trim_start_matches("Error: ")).ok();
    let envelope = parsed.as_ref().unwrap_or(&Value::Null);
    if failed || !envelope["error"].is_null() || parsed.is_none() {
        let reason = envelope["error"]["message"]
            .as_str()
            .or_else(|| envelope["error"].as_str())
            .or_else(|| envelope["message"].as_str())
            .unwrap_or(output);
        let reason = plain_terminal_text(reason);
        let first = reason
            .lines()
            .find(|s| !s.trim().is_empty())
            .unwrap_or("No output");
        return clip_cells(&single_line(first), 160).into();
    }
    let result = envelope.get("result").unwrap_or(envelope);
    let op = envelope["operation"]
        .as_str()
        .unwrap_or_else(|| operation(input));
    let items = result
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(result));
    let mut parts = Vec::new();
    if envelope["indexing"] == true || envelope["complete"] == false {
        parts.push("Indexing · results incomplete".into());
    }
    if result.is_array() && matches!(op, "findReferences" | "references") {
        let files = items
            .iter()
            .filter_map(|item| uri(target(item)))
            .collect::<HashSet<_>>()
            .len();
        parts.push(format!(
            "{} in {}",
            count(items.len(), "reference"),
            count(files, "file")
        ));
    } else if result.is_array()
        && matches!(
            op,
            "documentSymbol" | "workspaceSymbol" | "document_symbols" | "symbols"
        )
    {
        parts.push(count(symbol_count(items), "symbol"));
    }
    if let Some(first) = items.first() {
        let item = target(first);
        // Current receipts flatten coordinates. Stored protocol replies have a range instead.
        let pos = item.get("line").map(|_| item).or_else(|| {
            [
                "targetSelectionRange",
                "selectionRange",
                "targetRange",
                "range",
            ]
            .iter()
            .find_map(|key| item[*key].get("start"))
        });
        if let Some(name) = first["name"].as_str().or_else(|| item["name"].as_str()) {
            parts.push(clean(name));
        }
        if let Some(file) = uri(item).or_else(|| {
            envelope["path"]
                .as_str()
                .or_else(|| input["filePath"].as_str())
                .filter(|_| pos.is_some())
        }) {
            parts.push(location(
                path(file, workspace),
                pos.unwrap_or(&Value::Null),
                envelope["position_base"] == 1,
            ));
        }
        let contents = item["contents"].get(0).unwrap_or(&item["contents"]);
        if let Some(text) = contents.as_str().or_else(|| contents["value"].as_str()) {
            parts.push(clip_cells(&clean(text), 120).into());
        }
    }
    if let Some(note) = envelope["note"].as_str() {
        parts.push(clean(note));
    }
    if parts.is_empty() {
        "No results".into()
    } else {
        parts.join(" · ")
    }
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::{presentation, progress, tool_view};
    use serde_json::json;

    #[test]
    fn lsp_labels_and_details_share_safe_fields_across_layouts() {
        let root = std::env::temp_dir().join("workspace");
        let input = json!({"filePath":root.join("src/app.py"), "line":12, "character":4, "operation":"goToDefinition", "pythonEnv":".venv", "timeout_secs":60, "args":["private"], "server":"private", "env":{"key":"private"}, "settings":"private", "query":{"unexpected":"private"}});
        let uri = reqwest::Url::from_file_path(root.join("src/other file.py")).unwrap();
        let output = json!({"result":[{"targetUri":uri.as_str(), "targetSelectionRange":{"start":{"line":2,"character":6}}}]}).to_string();
        for name in ["LSP", "lsp"] {
            let workspace = Some(root.as_path());
            let expected = "LSP(goToDefinition, src/app.py:12:4)";
            assert_eq!(
                tool_view::display_label(name, &input, workspace, None),
                expected
            );
            assert_eq!(
                progress::tool_preview_in_workspace(name, &input, workspace),
                expected
            );
            for compact in [true, false] {
                let _layout = presentation::scoped(false, compact);
                let short = tool_view::finished(name, &input, &output, false, None, workspace);
                let full = tool_view::expanded_block(name, &input, &output, false, None, workspace);
                for text in [change_view::plain(&short), change_view::plain(&full)] {
                    assert!(
                        text.contains(expected) && text.contains("src/other file.py:3:7"),
                        "{text}"
                    );
                }
                for text in [
                    change_view::plain(&full),
                    tool_view::detail_body(name, &input, &output),
                    tool_view::copy_command(name, &input),
                ] {
                    assert!(
                        text.contains("pythonEnv")
                            && text.contains(".venv")
                            && text.contains("timeout_secs")
                            && !text.contains("private"),
                        "{text}"
                    );
                }
            }
        }
    }

    #[test]
    fn lsp_non_position_calls_and_legacy_coordinates() {
        for op in ["workspaceSymbol", "documentSymbol", "diagnostics"] {
            let input = json!({"filePath":"lib.rs", "operation":op,"query":"search\nterm", "line":1,"character":1});
            assert_eq!(
                label(&input, None),
                format!("LSP({op}, lib.rs, query: search term)")
            );
            assert!(safe_input(&input).get("line").is_none());
        }
        assert_eq!(safe_input(&json!({"raw":true}))["raw"], true);
        let input = json!({"path":"old.rs", "action":"hover", "line":0,"character":3});
        assert_eq!(label(&input, None), "LSP(hover, old.rs:1:4)");
    }

    #[test]
    fn lsp_counts_indexing_errors_and_position_base() {
        let item = json!({"path":"src/main.rs", "line":2,"character":4});
        let output = json!({"operation":"findReferences", "position_base":1, "result":[item,item,{"uri":"other.rs"}]}).to_string();
        assert_eq!(
            summary(&Value::Null, &output, false, None),
            "3 references in 2 files · src/main.rs:2:4"
        );
        let symbols = json!({"operation":"documentSymbol", "result":[{"name":"Foo", "children":[{"name":"bar"}]}]}).to_string();
        assert_eq!(
            summary(&Value::Null, &symbols, false, None),
            "2 symbols · Foo"
        );
        for partial in [
            json!({"indexing":true,"result":null}),
            json!({"complete":false,"result":[]}),
        ] {
            assert!(summary(&Value::Null, &partial.to_string(), false, None).contains("incomplete"));
        }
        let error =
            json!({"error":{"message":"\u{1b}[31mserver failed\u{1b}[0m\nstack"}}).to_string();
        assert_eq!(summary(&Value::Null, &error, true, None), "server failed");
    }

    #[test]
    fn lsp_install_fix_stays_visible_in_both_collapsed_layouts() {
        let input = json!({"operation":"findReferences", "filePath":"crates/runtime/src/native_engine/tool_loop/bash_batch.rs", "line":7, "character":17});
        let output = "Error: rust-analyzer is not installed in the active Rust toolchain.\nFix: dcl lsp install rust --yes\nToolchain: stable-x86_64-unknown-linux-gnu\nRetry instructions";
        for compact in [false, true] {
            let _layout = presentation::scoped(false, compact);
            let short = tool_view::finished("LSP", &input, output, true, None, None);
            assert!(tool_view::is_message_block(&short));
            assert!(change_view::render(&short[1], 80, false)
                .contains("Error: rust-analyzer is not installed"));
            assert_eq!(
                change_view::render(&short[2], 40, false).trim(),
                "Fix: dcl lsp install rust --yes"
            );
            assert!(
                change_view::plain(&short).contains("Toolchain: stable-x86_64-unknown-linux-gnu")
            );
            assert!(!change_view::plain(&short).contains("Retry instructions"));
            let full = tool_view::expanded_block("LSP", &input, output, true, None, None);
            assert!(change_view::plain(&full).contains("Retry instructions"));
        }
    }

    #[test]
    fn lsp_running_and_finished_narrow_rows_keep_position() {
        let input = json!({"operation":"findReferences", "filePath":"very/long/path/to/a/目录/main.rs", "line":213,"character":42});
        let running = change_view::running_tool_call(&label(&input, None), Some(3));
        for compact in [false, true] {
            let _layout = presentation::scoped(false, compact);
            let short = tool_view::numbered(
                tool_view::finished("LSP", &input, "[]", false, None, None),
                Some(3),
            );
            for line in [&running, &short[0]] {
                for width in [24, 32, 40, 52, 80] {
                    let row = change_view::render(line, width, false);
                    assert!(
                        row.width() <= width && row.contains("main.rs:213:42"),
                        "{row}"
                    );
                }
            }
        }
    }
}
