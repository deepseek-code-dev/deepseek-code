//! Linux only. Prepare source for the existing CUA evaluator, never execute it here.

use anyhow::{anyhow, ensure, Result};
use rustix::fs::{openat2, Mode, OFlags, ResolveFlags, CWD};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const LIMIT: u64 = 128 * 1024;

pub(super) fn source(input: &Value) -> Result<String> {
    let root = crate::runtime::resolve_default_data_dir()
        .map_err(|_| anyhow!("CUA skill directory unavailable"))?;
    source_at(&root, input)
}

fn source_at(root: &Path, input: &Value) -> Result<String> {
    ensure!(
        input["code"] == "cua.runSkill()"
            && input.as_object().is_some_and(|obj| obj.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "code" | "skill" | "sha256" | "args" | "display" | "timeout_ms"
                )
            }))
            && input.get("display").is_none_or(Value::is_string)
            && input.get("timeout_ms").is_none_or(Value::is_u64),
        "Invalid CUA skill request"
    );
    let name = input["skill"].as_str().unwrap_or_default();
    ensure!(
        (1..=255).contains(&name.len())
            && name.as_bytes()[0].is_ascii_alphanumeric()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "Invalid CUA skill name"
    );
    let hash = input["sha256"].as_str().unwrap_or_default();
    ensure!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
        "Expected lowercase SHA256 for CUA skill"
    );
    let args = &input["args"];
    ensure!(
        args.is_object() && safe_keys(args),
        "Invalid CUA skill args"
    );
    let data = args.to_string();
    let display = input["display"].as_str().unwrap_or_default();
    ensure!(
        !data.contains("vault://") && !display.contains("vault://"),
        "Vault references are not allowed in CUA skills"
    );

    let bytes = read_script(root, name).map_err(|_| anyhow!("Cannot read CUA skill script"))?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == hash,
        "CUA skill SHA256 mismatch"
    );
    let body = std::str::from_utf8(&bytes).map_err(|_| anyhow!("CUA skill must be UTF-8"))?;
    ensure!(
        !body.contains("vault://"),
        "Vault references are not allowed in CUA skills"
    );
    // Quote the serialized JSON again: only a string literal enters JS syntax.
    let literal = Value::String(data).to_string();
    Ok(format!(
        "return await (async (args) => {{\n{body}\n}})(JSON.parse({literal}))"
    ))
}

fn safe_keys(value: &Value) -> bool {
    match value {
        Value::Object(obj) => obj.iter().all(|(key, item)| {
            !matches!(key.as_str(), "__proto__" | "constructor" | "prototype") && safe_keys(item)
        }),
        Value::Array(items) => items.iter().all(safe_keys),
        _ => true,
    }
}

fn read_script(root: &Path, name: &str) -> std::io::Result<Vec<u8>> {
    // Pin the account root and resolve the entire relative path in one syscall.
    // Fail closed if openat2 is unavailable. Never reopen a checked pathname.
    if !root.is_absolute() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let dir = openat2(
        CWD,
        root,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?;
    let file = File::from(openat2(
        dir,
        format!("skills/{name}/scripts/cua.js"),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    )?);
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > LIMIT {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    const SCRIPT: &str = "skills/demo-1/scripts/cua.js";

    fn fixture(body: &[u8]) -> (TempDir, Value) {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(SCRIPT);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, body).unwrap();
        let input = json!({
            "code": "cua.runSkill()", "skill": "demo-1", "args": {},
            "sha256": format!("{:x}", Sha256::digest(body)),
        });
        (root, input)
    }

    #[test]
    fn args_are_only_json_data() {
        let (root, mut input) = fixture(b"return args; // end");
        input["display"] = json!(":1");
        input["timeout_ms"] = json!(1000);
        input["args"] = json!({"text": "\")); throw 1; //\n${bad()}\\", "items": [null, true]});
        let js = source_at(root.path(), &input).unwrap();
        let literal = js
            .strip_prefix("return await (async (args) => {\nreturn args; // end\n})(JSON.parse(")
            .unwrap()
            .strip_suffix("))")
            .unwrap();
        let data: String = serde_json::from_str(literal).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&data).unwrap(), input["args"]);
    }

    #[test]
    fn rejects_paths_unknown_fields_and_unsafe_args() {
        let (root, input) = fixture(b"return args");
        for (key, value) in [
            ("skill", json!("../skills/demo-1")),
            ("skill", json!("demo-1/")),
            ("skill", json!("非ASCII")),
            ("path", json!(SCRIPT)),
            ("vault", Value::Null),
            ("target", json!({})),
            ("args", json!([])),
            ("args", json!({"x": [{"__proto__": {}}]})),
            ("args", json!({"constructor": {"prototype": {}}})),
            ("args", json!({"x": ["secret: vault://demo/key"]})),
            ("args", json!({"vault://demo/key": true})),
        ] {
            let mut bad = input.clone();
            bad[key] = value;
            assert!(source_at(root.path(), &bad).is_err(), "{key}");
        }
    }

    #[test]
    fn checks_exact_bytes_and_redacts_errors() {
        let (root, mut input) = fixture(b"private\r\n");
        let hash = input["sha256"].as_str().unwrap().to_owned();
        input["sha256"] = json!(hash.to_uppercase());
        assert!(source_at(root.path(), &input).is_err());
        input["sha256"] = json!(hash);
        fs::write(root.path().join(SCRIPT), b"private\n").unwrap();
        let error = source_at(root.path(), &input).unwrap_err();
        assert_eq!(format!("{error:#}"), "CUA skill SHA256 mismatch");
    }

    #[test]
    fn rejects_vault_body_invalid_utf8_and_oversize() {
        for body in [b"// vault://demo/key".to_vec(), vec![255], vec![32; 131073]] {
            let (root, input) = fixture(&body);
            assert!(source_at(root.path(), &input).is_err());
        }
        let (root, input) = fixture(&vec![32; LIMIT as usize]);
        assert!(source_at(root.path(), &input).is_ok());
    }

    #[test]
    fn rejects_links_even_with_matching_hash() {
        for part in ["skills", "skills/demo-1", "skills/demo-1/scripts", SCRIPT] {
            let (root, input) = fixture(b"return 1");
            let path = root.path().join(part);
            let other = root.path().join("other");
            fs::rename(&path, &other).unwrap();
            symlink(other, path).unwrap();
            assert!(source_at(root.path(), &input).is_err(), "{part}");
        }
        let (root, input) = fixture(b"return 1");
        fs::hard_link(root.path().join(SCRIPT), root.path().join("alias")).unwrap();
        assert!(source_at(root.path(), &input).is_err());
    }

    #[test]
    fn rejects_missing_file_directory_and_fifo() {
        let (root, input) = fixture(b"");
        let path = root.path().join(SCRIPT);
        fs::remove_file(&path).unwrap();
        let error = source_at(root.path(), &input).unwrap_err();
        assert_eq!(format!("{error:#}"), "Cannot read CUA skill script");
        fs::create_dir(&path).unwrap();
        assert!(source_at(root.path(), &input).is_err());
        fs::remove_dir(&path).unwrap();
        rustix::fs::mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
        assert!(source_at(root.path(), &input).is_err());
    }
}
