//! Project only values, not JSON keys, escaping, or provider metadata. Redact
//! before making fragments so a credential split across pages cannot leak.
use crate::services::{compaction::credentials, feedback};
use crate::tools::{content_compat, github, web};
use serde_json::{json, Value};
use std::sync::LazyLock;

pub(crate) fn argument_text(name: &str, input: &Value, secrets: &[String]) -> String {
    let safe;
    let input = if name == "Bash" {
        safe = crate::tools::bash_credentials::display_input(name, input.clone());
        &safe
    } else {
        input
    };
    let mut values = Vec::new();
    for (key, value) in input.as_object().into_iter().flatten() {
        match (name, key.as_str()) {
            ("Config", "value") => {
                if let Some(section) = input["key"].as_str() {
                    let visible = content_compat::redacted(&json!({(section): value}));
                    collect(&visible, false, secrets, &mut values);
                }
            }
            ("McpInstall", "env" | "headers") | ("WebFetch", "headers") => {
                collect(value, true, secrets, &mut values);
            }
            _ => collect(value, private_key(key), secrets, &mut values),
        }
    }
    values.join("\n")
}

fn private_key(key: &str) -> bool {
    feedback::credential_key(key) || matches!(key.to_ascii_lowercase().as_str(),
        "token" | "cookie" | "set-cookie" | "passwd" | "passphrase" | "private_key" | "privatekey" | "密码" | "密钥" | "令牌")
}

fn collect(value: &Value, private: bool, secrets: &[String], values: &mut Vec<String>) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                collect(value, private || private_key(key), secrets, values);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect(item, private, secrets, values);
            }
        }
        Value::String(text) => {
            let mut visible = if private || sensitive_url(text) {
                String::new()
            } else {
                let masked = credentials::masked(text, secrets);
                let masked = crate::super_agent::review::redact_text(&masked);
                github::redact(&masked)
            };
            // References are safe even in a password field or Bearer header.
            // Do not consult the Vault or copy the surrounding private text.
            if text.contains("vault://") {
                static REFERENCE: LazyLock<regex::Regex> = LazyLock::new(|| {
                    regex::Regex::new(r"vault://[A-Za-z0-9_.-]{1,64}/[A-Za-z0-9_.-]{1,64}").unwrap()
                });
                for reference in REFERENCE.find_iter(text).map(|m| m.as_str()) {
                    if !visible.contains(reference) {
                        if !visible.is_empty() {
                            visible.push('\n');
                        }
                        visible.push_str(reference);
                    }
                }
            }
            if !visible.is_empty() {
                values.push(visible);
            }
        }
        Value::Bool(_) | Value::Number(_) if !private => {
            values.push(credentials::masked(&value.to_string(), secrets));
        }
        _ => (),
    }
}

fn sensitive_url(text: &str) -> bool {
    text.contains("://")
        && reqwest::Url::parse(text).is_ok_and(|url| {
            url.password().is_some()
                || (matches!(url.scheme(), "http" | "https" | "ws" | "wss")
                    && (!url.username().is_empty() || web::sensitive_query(&url)))
        })
}
