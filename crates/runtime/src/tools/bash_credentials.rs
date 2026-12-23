//! Redact only Bash presentation copies. Never feed this text to the shell,
//! hooks, permission checks or command matching.
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const MASK: &str = "[REDACTED]";

// Match the label, then consume a shell word (including concatenated quoted
// pieces). Never interpret a generic -p as a password: psql and redis use ports.
static LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)\b(?:mysql_pwd|pgpassword|rediscli_auth|(?:db|database|mysql|redis|pg)[_-]?(?:password|passwd|pass|pwd)|password|passwd|api[_-]?key|access_token|auth_token|[a-z0-9_]+_(?:password|passwd|api_key|access_token|auth_token))['"]?=|"#,
        r#"(?m:^[ \t]*\++[ \t]+(?:(?:export|local|declare|readonly)[ \t]+)?(?:pass|token|secret|[a-z_]+_(?:pass|token|secret))=)|"#,
        r#"(?P<header>\b(?:proxy-authorization|authorization|x-api-key|api-key|x-auth-token)['"]?[ \t]*:[ \t]*['"]?(?:(?:bearer|basic|token)[ \t]+)?)|"#,
        r#"(?m:^[ \t]*(?:password|passwd|requirepass)[ \t]*[:=][ \t]*|(?P<json>["'](?:password|passwd|requirepass)["'][ \t]*:[ \t]*))|"#,
        r#"(?:^|[\s'";|&])--(?:password|requirepass|masterauth|api-key|access-token)(?:=|[ \t]+)|"#,
        r#"(?m:(?:^[ \t]*(?:\d+[:\t][ \t]*)?|\bconfig[ \t]+set[ \t]+|['"])(?:requirepass|masterauth)[ \t]+)|"#,
        r#"(?m:^[ \t]*(?:1\) )?"?requirepass"?[ \t]*\r?\n(?:2\) )?)|"#,
        r#"\b(?:mysql|mariadb|postgres(?:ql)?|rediss?|mongodb(?:\+srv)?|https?)://[^\s:/@'"<>]*:|"#,
        r#"(?-i:[ \t]['"]?(?P<short>-p|-a[ \t]+|-u[ \t]*|--user(?:=|[ \t]+)))"#,
    )).unwrap()
});

static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:\$[A-Za-z_]\w*|\$\{[A-Za-z_]\w*\}|vault://[\w.-]+/[\w.-]+|\[REDACTED\])$"#)
        .unwrap()
});

// Node prints inspected arrays with single quotes, double quotes or backticks.
// Require a login marker, not just two strings, and keep the account visible.
static LOGIN: LazyLock<Regex> = LazyLock::new(|| {
    let string = r#"(?:'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"|`(?:\\.|[^`\\])*`)"#;
    let password_type = r#"\btype['"]?\s*:\s*['"]?password\b['"]?"#;
    let value = r#"\bvalue['"]?\s*:\s*"#;
    Regex::new(&format!(
        r#"(?ix)
        (?:
            (?:\b(?:filled|login|credentials)['"]?\s*[:,=]?|
               \[\s*\w+\s*,\s*(?:password|passwd|pass|pwd|pw)\s*\]\s*=)\s*\[\s*{string}\s*,\s*|
            \[\s*['"][^\s'"@]+@[^\s'"@]+['"]\s*,\s*|
            {password_type}[^{{}}]*?{value}|
            (?P<assignment>\b(?:password|passwd|pass|pwd|pw)['"]?\s*[:=]\s*)|
            \b(?:fill|set|type|setValue)\(\s*(?:['"](?:password|passwd)['"]|\w*inputs?\s*\[1\])\s*,\s*|
            \b\w*inputs?\s*\[1\]\.value\s*=\s*
        )(?P<value>{string})|
        {value}(?P<reversed>{string})[^{{}}]*?{password_type}"#
    ))
    .unwrap()
});

// A bare code=, key=, port or test count is not an authentication factor.
static OTP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)(?:\b(?:email[ _-]?code|verification[ _-]?code|otp)\b|验证码)['"]?[ \t]*"#,
        r#"(?:key[ \t]*=[ \t]*['"]?(?P<key>[^\s,'";]+)['"]?[, \t]+code[ \t]*)?"#,
        r#"[:=：][ \t]*['"]?(?P<value>[0-9]{4,8})\b"#,
    ))
    .unwrap()
});

fn remember(literals: &mut Vec<String>, inner: &str) {
    if (6..=512).contains(&inner.len()) && literals.len() < 64 && !inner.contains(MASK) {
        literals.push(inner.to_owned());
    }
}

fn login_values(text: &str, pattern: &Regex, literals: &mut Vec<String>) -> Option<String> {
    let mut result = String::new();
    let mut last = 0;
    for cap in pattern.captures_iter(text) {
        let value = cap.name("value").or_else(|| cap.name("reversed"));
        for token in [cap.name("key"), value].into_iter().flatten() {
            let (start, end) = if token.as_str().starts_with(['\'', '"', '`']) {
                (token.start() + 1, token.end() - 1)
            } else {
                (token.start(), token.end())
            };
            let inner = &text[start..end];
            if inner.is_empty()
                || inner == MASK
                || (cap.name("assignment").is_some() && REFERENCE.is_match(inner))
            {
                continue;
            }
            result.push_str(&text[last..start]);
            result.push_str(MASK);
            last = end;
            remember(literals, inner);
        }
    }
    if last == 0 {
        return None;
    }
    result.push_str(&text[last..]);
    Some(result)
}

fn word(text: &str, mut quote: Option<char>, json: bool) -> &str {
    let mut escape = false;
    for (i, c) in text.char_indices() {
        if escape {
            escape = false;
        } else if c == '\\' && quote != Some('\'') {
            escape = true;
        } else if quote == Some(c) {
            quote = None;
            if json {
                return &text[..i];
            }
        } else if quote.is_none() {
            if c == '\'' || c == '"' {
                quote = Some(c);
            } else if c.is_whitespace() || ";|&<>".contains(c) || (json && ",}".contains(c)) {
                return &text[..i];
            }
        }
    }
    text
}

fn client(segment: &str, names: &[&str]) -> bool {
    let mut wrapped = false;
    for part in segment.split_ascii_whitespace() {
        let bin = part
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .trim_matches(['\'', '"']);
        if names.contains(&bin.trim_end_matches(".exe")) {
            return true;
        }
        if matches!(
            bin,
            "env"
                | "sudo"
                | "command"
                | "exec"
                | "time"
                | "docker"
                | "podman"
                | "bash"
                | "sh"
                | "timeout"
        ) {
            wrapped = true;
        } else if !wrapped && !part.contains('=') && !part.starts_with('+') {
            break;
        }
    }
    false
}

fn redact(text: &str, literals: &mut Vec<String>) -> Option<String> {
    let login = login_values(text, &LOGIN, literals);
    let otp = login_values(login.as_deref().unwrap_or(text), &OTP, literals);
    let masked = otp.or(login);
    let text = masked.as_deref().unwrap_or(text);
    let mut result = String::new();
    let mut last = 0;
    let mut segment_start = 0;
    let mut scanned = 0;
    for cap in LABEL.captures_iter(text) {
        let label = cap.get(0).unwrap();
        if label.start() < last {
            continue;
        }
        let mut start = label.end();
        let tail = &text[start..];
        // Avoid rescanning the whole line for each ordinary -p flag.
        if let Some(pos) = text[scanned..label.start()].rfind([';', '|', '&', '\n', '(', ')']) {
            segment_start = scanned + pos + 1;
        }
        scanned = label.start();
        let prefix = &text[segment_start..scanned];
        if label.as_str().trim_start().starts_with("--")
            && label.as_str().ends_with([' ', '\t'])
            && (tail.starts_with('-')
                || (label.as_str().trim() == "--password"
                    && client(prefix, &["psql", "pg_dump", "pg_restore"])))
        {
            continue;
        }
        let enclosing = label
            .as_str()
            .trim_start()
            .chars()
            .next()
            .filter(|c| matches!(c, '\'' | '"'));
        let value = if label.as_str().contains("://") {
            let Some((password, _)) = tail
                .split(['/', '?', '#', ' ', '\n', '\t', '"', '\''])
                .next()
                .and_then(|part| part.rsplit_once('@'))
            else {
                continue;
            };
            password
        } else if let Some(flag) = cap.name("short") {
            let names: &[&str] = match flag.as_str().trim() {
                "-p" => &[
                    "mysql",
                    "mysqladmin",
                    "mysqldump",
                    "mysqlcheck",
                    "mariadb",
                    "mariadb-dump",
                ],
                "-a" => &["redis-cli", "valkey-cli"],
                _ => &["curl"],
            };
            if !client(prefix, names) {
                continue;
            }
            let token = word(tail, enclosing, false);
            if names == ["curl"] {
                let Some((user, password)) = token.split_once(':') else {
                    continue;
                };
                start += user.len() + 1;
                password
            } else {
                token
            }
        } else if cap.name("header").is_some() {
            let tail = tail.trim_start_matches(['\'', '"']);
            start = text.len() - tail.len();
            let quote = text[..label.start()]
                .chars()
                .next_back()
                .filter(|c| matches!(c, '\'' | '"'));
            if let Some(q) = quote {
                tail.split([q, '\r', '\n']).next().unwrap_or_default()
            } else {
                tail.split(['\'', '"', ' ', '\t', '\r', '\n', ';', '|'])
                    .next()
                    .unwrap_or_default()
            }
        } else {
            let outer = enclosing
                .filter(|_| !label.as_str().contains(':'))
                .or_else(|| {
                    text[..label.start()]
                        .chars()
                        .next_back()
                        .filter(|c| matches!(c, '\'' | '"') && label.as_str().ends_with('='))
                });
            word(tail, outer, cap.name("json").is_some())
        };
        // Preserve enclosing quotes, including Bash's + '...-psecret' trace.
        let inner = value.trim_matches(['\'', '"']);
        if inner.is_empty() || REFERENCE.is_match(inner) {
            continue;
        }
        start += value.len() - value.trim_start_matches(['\'', '"']).len();
        result.push_str(&text[last..start]);
        result.push_str(MASK);
        last = start + inner.len();
        remember(literals, inner);
    }
    if last == 0 {
        return masked;
    }
    result.push_str(&text[last..]);
    Some(result)
}

fn fields(value: &mut Value, keys: &[&str], literals: &mut Vec<String>) -> bool {
    let mut changed = false;
    if let Some(commands) = value.get_mut("commands").and_then(Value::as_array_mut) {
        for command in commands {
            changed |= fields(command, keys, literals);
        }
    }
    for key in keys {
        if let Some(Value::String(text)) = value.get_mut(*key) {
            if let Some(safe) = redact(text, literals) {
                *text = safe;
                changed = true;
            }
        }
    }
    for key in keys {
        if let Some(Value::String(text)) = value.get_mut(*key) {
            changed |= echoes(text, literals);
        }
    }
    changed
}

fn echoes(text: &mut String, literals: &[String]) -> bool {
    let mut changed = false;
    for literal in literals {
        if text.contains(literal) && !MASK.contains(literal.as_str()) {
            *text = text.replace(literal, MASK);
            changed = true;
        }
    }
    changed
}

pub(crate) fn display_input(name: &str, mut input: Value) -> Value {
    if matches!(name, "Browser" | "Bash") {
        super::login_links::scrub_value(&mut input);
    }
    if name == "Bash" {
        fields(&mut input, &["command", "description"], &mut Vec::new());
    }
    input
}

pub(crate) fn display(text: &str) -> std::borrow::Cow<'_, str> {
    let mut literals = Vec::new();
    if let Some(mut safe) = redact(text, &mut literals) {
        echoes(&mut safe, &literals);
        super::login_links::scrub(&mut safe);
        std::borrow::Cow::Owned(safe)
    } else {
        super::login_links::mask(text)
    }
}

pub(crate) fn task(value: &mut Value) {
    super::login_links::scrub_value(value);
    let mut literals = Vec::new();
    if let Some(metadata) = value.get_mut("metadata") {
        fields(metadata, &["command"], &mut literals);
    }
    shell_fields(value, &mut literals);
    for key in ["output", "result"] {
        if let Some(Value::String(text)) = value.get_mut(key) {
            output(text, &mut literals);
        }
    }
}

// A non-zero exit can prepend Error: and hooks can append text. Parse the
// leading JSON separately so shell quotes and newlines survive serialization.
fn output(raw: &mut String, literals: &mut Vec<String>) {
    let body = raw.strip_prefix("Error: ").unwrap_or(raw);
    let body = body
        .strip_prefix('[')
        .and_then(|body| body.split_once("] "))
        .map_or(body, |(_, tail)| tail);
    if body.trim_start().starts_with('{') {
        let mut stream = serde_json::Deserializer::from_str(body).into_iter::<Value>();
        if let Some(Ok(mut value)) = stream.next().filter(|item| {
            item.as_ref().is_ok_and(|v| {
                [
                    "stdout",
                    "stderr",
                    "message",
                    "error",
                    "command",
                    "subject",
                    "description",
                    "file_tool_results",
                    "results",
                ]
                .iter()
                .any(|key| v.get(*key).is_some())
            })
        }) {
            let end = stream.byte_offset();
            let suffix = &body[end..];
            let changed = shell_fields(&mut value, literals);
            let mut safe = redact(suffix, literals).unwrap_or_else(|| suffix.to_owned());
            echoes(&mut safe, literals);
            if changed || safe != suffix {
                *raw = format!("{}{value}{safe}", &raw[..raw.len() - body.len()]);
            }
            return;
        }
    }
    if let Some(safe) = redact(raw, literals) {
        *raw = safe;
    }
    echoes(raw, literals);
}

fn shell_fields(value: &mut Value, literals: &mut Vec<String>) -> bool {
    let mut changed = fields(
        value,
        &[
            "stdout",
            "stderr",
            "error",
            "message",
            "hook_context",
            "command",
            "description",
            "subject",
        ],
        literals,
    );
    if let Some(receipts) = value.get_mut("file_tool_results") {
        changed |= receipt_text(receipts, literals);
    }
    if let Some(rows) = value.get_mut("results").and_then(Value::as_array_mut) {
        for row in rows {
            changed |= shell_fields(row, literals);
        }
    }
    changed
}

// Single-file results and ApplyPatch's per-change rows can contain the same
// diff twice. Only edit presentation strings, never paths or rewind baselines.
fn receipt_text(value: &mut Value, literals: &mut Vec<String>) -> bool {
    let mut changed = false;
    match value {
        Value::Array(items) => {
            for item in items {
                changed |= receipt_text(item, literals);
            }
        }
        Value::Object(_) => {
            changed |= fields(
                value,
                &["text", "message", "content", "error", "notice"],
                literals,
            );
            for key in ["result", "changes", "file_change", "diff", "rows", "error"] {
                if let Some(child) = value.get_mut(key) {
                    changed |= receipt_text(child, literals);
                }
            }
        }
        _ => (),
    }
    changed
}

pub(crate) fn completed(input: &mut Value, raw: &mut String) {
    super::login_links::scrub_value(input);
    super::login_links::scrub(raw);
    let mut literals = Vec::new();
    fields(input, &["command", "description"], &mut literals);
    output(raw, &mut literals);
}

pub(crate) fn stored(input: Option<&mut String>, raw: Option<&mut String>) {
    let mut literals = Vec::new();
    if let Some(input) = input {
        super::login_links::scrub(input);
        if let Ok(mut args) = serde_json::from_str::<Value>(input) {
            if fields(&mut args, &["command", "description"], &mut literals) {
                *input = args.to_string();
            }
        } else if let Some(safe) = redact(input, &mut literals) {
            *input = safe;
        }
    }
    if let Some(raw) = raw {
        super::login_links::scrub(raw);
        output(raw, &mut literals);
    }
}

pub(crate) fn block(block: &mut Value) {
    if matches!(
        block["name"].as_str(),
        Some("Browser" | "functions.Browser")
    ) {
        super::login_links::scrub_value(block);
        return;
    }
    if !matches!(block["name"].as_str(), Some("Bash" | "functions.Bash")) {
        return;
    }
    for key in ["input", "arguments"] {
        match block.get_mut(key) {
            Some(Value::String(text)) => stored(Some(text), None),
            Some(input) => {
                super::login_links::scrub_value(input);
                fields(input, &["command", "description"], &mut Vec::new());
            }
            None => (),
        }
    }
}

pub(crate) fn result_content(value: &mut Value) {
    match value {
        Value::String(text) => stored(None, Some(text)),
        Value::Array(parts) => {
            for part in parts {
                if matches!(
                    part["type"].as_str(),
                    Some("text" | "input_text" | "output_text")
                ) {
                    if let Some(Value::String(text)) = part.get_mut("text") {
                        stored(None, Some(text));
                    }
                }
            }
        }
        _ => (),
    }
}

pub(crate) fn native(value: &mut Value) {
    let mut tools = std::collections::HashMap::new();
    if let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) {
        for item in items {
            if item["type"] == "reasoning" {
                for key in ["content", "summary"] {
                    if let Some(value) = item.get_mut(key) {
                        super::login_links::scrub_value(value);
                    }
                }
            } else if item["type"] == "function_call" {
                if let Some(id) = item["call_id"].as_str() {
                    match item["name"].as_str() {
                        Some("Bash" | "functions.Bash") => tools.insert(id.to_owned(), "Bash"),
                        Some("Browser" | "functions.Browser") => {
                            tools.insert(id.to_owned(), "Browser")
                        }
                        _ => tools.remove(id),
                    };
                }
                block(item);
            } else if item["type"] == "function_call_output" {
                let name = item["call_id"].as_str().and_then(|id| tools.get(id));
                if let Some(output) = item.get_mut("output") {
                    match name.copied() {
                        Some("Bash") => result_content(output),
                        Some("Browser") => super::login_links::scrub_value(output),
                        _ => (),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "bash_credentials_tests.rs"]
mod tests;
