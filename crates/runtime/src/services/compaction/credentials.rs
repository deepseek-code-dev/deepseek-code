//! Scrub the compaction copy, not the original conversation. In particular,
//! a quoted user request is not a safe substitute for a credential reference.
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        // Account/password pairs may contain arbitrary ASCII punctuation.
        r#"(?i)(?:账号|帐号|用户名)和密码[ \t]*(?:是|为|[:：=])[ \t]*\S+[ \t]+([^\s，。；]+)|"#,
        r#"(?:"#,
        r#"(?:(?:(?:access|refresh)[ _-]?)?token|api[ _-]?key|password|secret|authorization|密码|密钥|令牌)["']?[ \t]*(?:是|为|[:：=]|\bis\b)[ \t]*)"#,
        r#"(?:`([^`\n]+)`|"([^"\n]+)"|'([^'\n]+)'|([^\s,，。;；”"'}\[\]]+))"#,
    )).unwrap()
});

fn credentials(text: &str) -> impl Iterator<Item = regex::Match<'_>> {
    CREDENTIAL.captures_iter(text).filter_map(|captures| {
        captures
            .iter()
            .skip(1)
            .flatten()
            .next()
            .filter(|v| !v.as_str().starts_with("[REDACTED"))
    })
}

pub(crate) fn redact(text: &str) -> String {
    masked(text, &[])
}

pub(crate) fn masked(text: &str, secrets: &[String]) -> String {
    // Remove bearer tokens before assignment matching (Authorization: Bearer ...).
    let mut result = crate::services::feedback::redact_tokens(text, secrets);
    let ranges: Vec<_> = credentials(&result).map(|v| v.range()).collect();
    for range in ranges.into_iter().rev() {
        result.replace_range(range, "[REDACTED]");
    }
    result
}

/// Masks labelled values in file text that nobody asked to see, or returns None
/// when there are none. In source code `token: String` names a type, so only a
/// value with both letters and digits counts there.
pub(crate) fn mask_file_values(text: &str, source_code: bool) -> Option<String> {
    let secret = |value: &str| {
        !source_code
            || (value.len() >= 8
                && value.chars().any(|c| c.is_ascii_digit())
                && value.chars().any(|c| c.is_ascii_alphabetic())
                && !value.contains(['(', ':', '<', '$']))
    };
    let ranges: Vec<_> = credentials(text)
        .filter(|value| secret(value.as_str()))
        .map(|value| value.range())
        .collect();
    if ranges.is_empty() {
        return None;
    }
    let mut result = text.to_owned();
    for range in ranges.into_iter().rev() {
        result.replace_range(range, "[REDACTED]");
    }
    Some(result)
}

pub(crate) fn user_credentials(text: &str) -> impl Iterator<Item = &str> {
    credentials(text)
        .map(|v| v.as_str())
        .filter(|v| v.len() >= 6 && !v.eq_ignore_ascii_case("bearer"))
}

pub(super) fn user_secrets(rows: &[Value]) -> Vec<String> {
    // Also remove copies in subsequent assistant messages and tool arguments
    // where a value may have been used without the original label.
    let mut secrets = Vec::new();
    for row in rows.iter().filter(|r| r["role"] == "user") {
        let content = &row["content"];
        for text in content.as_str().into_iter().chain(
            content
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p["text"].as_str()),
        ) {
            secrets.extend(user_credentials(text).map(str::to_owned));
        }
    }
    secrets.sort_unstable();
    secrets.dedup();
    secrets
}

pub(crate) fn redact_rows(rows: &mut [Value]) {
    let secrets = user_secrets(rows);
    for row in rows {
        for field in ["content", "reasoning_content", "tool_calls"] {
            if let Some(value) = row.get_mut(field) {
                scrub(value, &secrets);
            }
        }
        // Some transports replay the provider's copy instead of the normalized
        // message. Never rewrite an already sealed compaction window.
        if let Some(native) = row.get_mut("provider_content") {
            if native["compaction"] != true {
                if let Some(items) = native.get_mut("items") {
                    scrub(items, &secrets);
                }
            }
        }
    }
}

/// Masks a record that the model never sees, so nothing depends on its values.
/// It also drops long random tokens, which carry no label that names them.
pub(crate) fn unseen(value: &mut Value) {
    if let Value::String(text) = value {
        // A tool result is often JSON in a string; a mask must not break it.
        if let Ok(mut inner @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str(text) {
            let before = inner.clone();
            unseen(&mut inner);
            if inner != before {
                *text = inner.to_string();
            }
            return;
        }
    }
    scrub(value, &[]);
    mask_tokens(value);
}

// Only skip the random-token heuristic after normal credential scrubbing.
// A magic prefix alone (or a truncated stream) is not evidence of an archive.
fn complete_gzip(text: &str) -> bool {
    use base64::Engine;
    use std::io::Read;
    if !text.starts_with("H4sI") || text.len() > 65536 {
        return false;
    }
    let encoded: Vec<_> = text.bytes().filter(|b| !matches!(b, b'\r' | b'\n')).collect();
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
        return false;
    };
    let mut decoder = flate2::bufread::GzDecoder::new(bytes.as_slice());
    const LIMIT: u64 = 1024 * 1024;
    std::io::copy(&mut decoder.by_ref().take(LIMIT + 1), &mut std::io::sink())
        .is_ok_and(|n| n <= LIMIT && decoder.get_ref().is_empty())
}

fn mask_tokens(value: &mut Value) {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9+/_-]{32,}").unwrap());
    let random = |token: &str| {
        let count = |test: fn(&u8) -> bool| token.bytes().filter(|b| test(b)).count();
        // Hashes have one case, paths have slashes, pictures are longer.
        token.len() <= 256
            && !token.contains('/')
            && count(u8::is_ascii_uppercase) >= 4
            && count(u8::is_ascii_lowercase) >= 4
            && count(u8::is_ascii_digit) >= 2
    };
    match value {
        Value::String(text) => {
            if let std::borrow::Cow::Owned(masked) =
                TOKEN.replace_all(text, |found: &regex::Captures| {
                    if random(&found[0]) {
                        "[REDACTED]".to_owned()
                    } else {
                        found[0].to_owned()
                    }
                })
            {
                *text = masked;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(mask_tokens),
        Value::Object(fields) => {
            let complete = fields.get("stdout_truncated").is_none_or(|v| v == false);
            for (key, item) in fields {
                if key == "stdout" && complete && item.as_str().is_some_and(complete_gzip) {
                    continue;
                }
                mask_tokens(item);
            }
        }
        _ => (),
    }
}

fn scrub(value: &mut Value, secrets: &[String]) {
    match value {
        Value::String(text) => *text = masked(text, secrets),
        Value::Array(items) => items.iter_mut().for_each(|item| scrub(item, secrets)),
        Value::Object(fields) => {
            for (key, item) in fields {
                match key.as_str() {
                    "id" | "type" | "name" | "tool_use_id" | "call_id" | "source" | "image_url"
                    | "signature" | "thoughtSignature" | "encrypted_content" => (),
                    "arguments" if item.is_string() => {
                        if let Ok(mut args) = serde_json::from_str::<Value>(item.as_str().unwrap())
                        {
                            let before = args.clone();
                            scrub(&mut args, secrets);
                            if args != before {
                                *item = Value::String(args.to_string());
                            }
                        } else {
                            scrub(item, secrets);
                        }
                    }
                    "password" | "token" | "api_key" | "access_token" | "refresh_token"
                    | "authorization" | "secret"
                        if item.is_string() =>
                    {
                        *item = Value::String("[REDACTED]".into());
                    }
                    _ => scrub(item, secrets),
                }
            }
        }
        _ => (),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_gzip_requires_a_complete_stream_and_keeps_secret_filters() {
        use base64::Engine;
        use std::io::Write;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
        gz.write_all(&[b'X'; 512]).unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(gz.finish().unwrap());
        let wrapped = encoded.as_bytes().chunks(76).map(|line| std::str::from_utf8(line).unwrap())
            .collect::<Vec<_>>().join("\n");
        let mut value = json!({"stdout":wrapped,"stderr":"token=fixture-secret"});
        unseen(&mut value);
        assert_eq!(value["stdout"], wrapped);
        assert_eq!(value["stderr"], "token=[REDACTED]");
        assert!(complete_gzip(&wrapped));
        assert!(!complete_gzip(&encoded[..encoded.len()-4]));
        let mut fake = json!({"stdout":"H4sIqX7vPz2LmN8rTb4KcW9sYd3HfJ6gRa5EuVoB1iCtMnQ"});
        unseen(&mut fake);
        assert_eq!(fake["stdout"], "[REDACTED]");
    }

    #[test]
    fn a_record_nobody_reads_keeps_no_random_token() {
        // Made-up values in the shape of a post-quantum key and a login code.
        let token = "qX7vPz2LmN8rTb4KcW9sYd3HfJ6gRa5EuVoB1iCtMnQ";
        let mut record = Value::String(
            serde_json::json!({"content":format!("\"dec\": \"mlkem768.600s.{token}\""), "lines":1})
                .to_string(),
        );
        unseen(&mut record);
        let inner: Value = serde_json::from_str(record.as_str().unwrap()).unwrap();
        assert_eq!(inner["content"], "\"dec\": \"mlkem768.600s.[REDACTED]\"");
        assert_eq!(inner["lines"], 1);
        let mut command = serde_json::json!({"command":format!("login --code '{token}'")});
        unseen(&mut command);
        assert_eq!(command["command"], "login --code '[REDACTED]'");
        for kept in [
            "0d0a46eec89373288097ded91efc75f1d2ab1210803da3a132b7df2f253b4c79",
            "/home/dev/Projects/Some-Long-Folder-2026/ReadMe12345.txt",
            "run_script OK\nresult: [\"Sign in\"]",
            "a_long_snake_case_identifier_with_2_digits_42",
        ] {
            let mut value = Value::String(kept.into());
            unseen(&mut value);
            assert_eq!(value, kept);
        }
    }
    use serde_json::json;

    #[test]
    fn native_replay_redacts_readable_copies_without_editing_signed_state() {
        let mut rows = [
            json!({"role":"user","content":"password: fixture_123"}),
            json!({"role":"assistant","provider_content":{"items":[
                {"type":"message","content":[{"type":"output_text","text":"echo fixture_123"}]},
                {"type":"reasoning","encrypted_content":"opaque-fixture_123"}
            ]}}),
            json!({"provider_content":{"compaction":true,"items":[{"id":"sealed","text":"fixture_123"}]}}),
        ];
        let sealed = rows[2].clone();
        redact_rows(&mut rows);
        let items = &rows[1]["provider_content"]["items"];
        assert_eq!(items[0]["content"][0]["text"], "echo [REDACTED]");
        assert_eq!(items[1]["encrypted_content"], "opaque-fixture_123");
        assert_eq!(rows[2], sealed);
    }

    #[test]
    fn quoted_credentials_and_reused_arguments_are_scrubbed_without_breaking_json() {
        let mut rows = [
            json!({"role":"user","content":[{"type":"text","text":"token是fixture_A123-xyz,继续"}]}),
            json!({"role":"assistant","tool_calls":[{"id":"call1","function":{"name":"Bash","arguments":r#"{"command":"echo fixture_A123-xyz"}"#}}]}),
        ];
        redact_rows(&mut rows);
        assert!(!json!(rows).to_string().contains("fixture_A123-xyz"));
        let args: Value = serde_json::from_str(
            rows[1]["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(args["command"], "echo [REDACTED]");
        assert_eq!(
            redact("Token ID: 1234, token budget: 100"),
            "Token ID: 1234, token budget: 100"
        );
        assert_eq!(redact("密码是`a b/c!`，继续"), "密码是`[REDACTED]`，继续");
        assert_eq!(
            redact("账号和密码是 user a;b]cd$e}f，继续"),
            "账号和密码是 user [REDACTED]，继续"
        );
        assert_eq!(
            redact("password: 1; step 1"),
            "password: [REDACTED]; step 1"
        );
        let json = r#"{"password":"a b","token":"123"}"#;
        let masked = r#"{"password":"[REDACTED]","token":"[REDACTED]"}"#;
        assert_eq!(redact(json), masked);
        assert_eq!(redact(masked), masked);
        assert_eq!(
            redact("Authorization: Bearer fixture_123"),
            "Authorization: [REDACTED]"
        );
    }
}
