//! Recover a saved result through Read, without extending the QuickJS filesystem.
use super::{model_output, model_tool_output, ExecutorHistory};
use crate::{
    db::session_store::SessionDb, memory::files::SafeDir, tools::bash_process::CommandMetadata,
};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::path::Path;

const LIMIT: usize = 1024 * 1024;
const UNAVAILABLE: &str = "Not a saved tool result from this session";

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// A path in text is a lookup hint, never a grant: another tool can print a
// convincing 'Saved tool result' line. Verify the actual producing occurrence.
fn expected_digest(session: &SessionDb, path: &str, file: &str, scoped: bool) -> Result<String> {
    let stem = file.strip_suffix(".txt").context(UNAVAILABLE)?;
    let bash = !scoped && stem.starts_with("bash-");
    ensure!(
        bash || (stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit())),
        UNAVAILABLE
    );
    ExecutorHistory::Session(session.clone()).read(|conn, id| {
        // Try ordinary previews before base64 overrides. Load original results
        // only for matching paths and stop at the first verified occurrence.
        let mut query = conn.prepare_cached(
            "SELECT t.id,t.name,t.output FROM deepseek_code_tool_sent_outputs s
             JOIN deepseek_code_tool_calls t ON t.id=s.tool_call_id
             JOIN deepseek_code_messages m ON m.id=t.message_id
             WHERE instr(s.output,?2)>0 AND m.conversation_id=?1 AND m.role='assistant'
               AND t.output IS NOT NULL
             UNION ALL
             SELECT t.id,t.name,t.output FROM deepseek_code_tool_calls t
             JOIN deepseek_code_messages m ON m.id=t.message_id
             WHERE instr(t.model_output,?2)>0 AND m.conversation_id=?1 AND m.role='assistant'
               AND t.output IS NOT NULL",
        )?;
        let mut rows = query.query([id, path])?;
        while let Some(row) = rows.next()? {
            let name = row.get_ref(1)?.as_str()?;
            if bash {
                if name == "Bash" {
                    let occurrence = row.get_ref(0)?.as_str()?;
                    if let Some(hash) = stream_digest(session.data_dir(), occurrence, file) {
                        return Ok(hash);
                    }
                }
                continue;
            }
            let raw = row.get_ref(2)?.as_str()?;
            let hash = if scoped {
                // base64 projection saves the original, not the rendered preview.
                digest(raw.as_bytes())
            } else {
                digest(model_tool_output(name, raw).as_bytes())
            };
            if hash == stem {
                return Ok(hash);
            }
            if matches!(name, "Grep" | "Glob") && !scoped {
                if let Ok(result) = serde_json::from_str::<serde_json::Value>(raw) {
                    if result["saved_output_sha256"] == stem {
                        return Ok(stem.to_owned());
                    }
                }
            }
        }
        anyhow::bail!(UNAVAILABLE)
    })
}

// Bash spools the exact pipe bytes, potentially more than t.output contains.
// Only a stream with a digest from that call can be recovered this way.
fn stream_digest(root: &Path, occurrence: &str, file: &str) -> Option<String> {
    let path = model_output::metadata_path(root, occurrence);
    let bytes = SafeDir::root(root)
        .ok()?
        .child_existing("cache")
        .ok()?
        .child_existing("tool-output-metadata")
        .ok()?
        .read(path.file_name()?.to_str()?, LIMIT)
        .ok()??;
    let CommandMetadata::SavedBash { streams, .. } = serde_json::from_slice(&bytes).ok()? else {
        return None;
    };
    streams
        .into_iter()
        .flatten()
        .find(|s| s.file == file)?
        .sha256
}

pub(crate) fn read(session: &SessionDb, path: &str, cwd: &str) -> Result<String> {
    let target = Path::new(path);
    let file = target
        .file_name()
        .and_then(|f| f.to_str())
        .context(UNAVAILABLE)?;
    // Stored projections use db::model_results::data_root (the parent of
    // data/sessions), while live previews use the runtime root directly.
    let root = session.data_dir();
    let scope = digest(session.id().as_bytes());
    let outputs = root.join("cache/tool-outputs");
    let scoped = target.parent() != Some(outputs.as_path());
    let stored = scoped && target != outputs.join(&scope).join(file);
    if stored {
        let data = root.join(crate::data_layout::DATA_DIR);
        ensure!(
            target == data.join("cache/tool-outputs").join(&scope).join(file),
            UNAVAILABLE
        );
    }
    let expected = expected_digest(session, path, file, scoped)?;
    crate::tools::resolve_read_path(path, cwd)?;
    let mut dir = SafeDir::root(root)?;
    if stored {
        dir = dir.child_existing(crate::data_layout::DATA_DIR)?;
    }
    dir = dir
        .child_existing("cache")?
        .child_existing("tool-outputs")?;
    if scoped {
        dir = dir.child_existing(&scope)?;
    }
    let bytes = dir.read(file, LIMIT)
        .context("Cannot read saved output safely (1 MiB limit; use Read with offset/limit for large files)")?
        .context("Saved tool result is no longer cached")?;
    ensure!(digest(&bytes) == expected, "Saved tool result has changed");
    String::from_utf8(bytes).context("Saved tool result is not UTF-8 text")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::session_store::Stores, tools::read::execute_bound};
    use serde_json::json;
    use std::fs;

    fn record(session: &SessionDb, id: &str, name: &str, raw: &str) -> Result<String> {
        let root = session.data_dir();
        let preview = model_output::ordinary_preview(name, raw, Some(id), Some(root), root);
        let history = ExecutorHistory::Session(session.clone());
        let message = session.write(|w| w.append("assistant", ""))?;
        let rendered = history.complete_model_result(
            &message,
            id,
            name,
            &json!({}),
            raw,
            false,
            &preview,
            root,
            false,
        )?;
        Ok(rendered.unwrap_or(preview))
    }

    fn saved(view: &str) -> &str {
        view.lines()
            .find_map(|line| line.strip_prefix("Saved tool result (")?.split_once("): "))
            .expect("saved output")
            .1
    }

    #[test]
    fn saved_output_checks_origin_and_integrity_without_edit_access() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stores = Stores::open(root.path())?;
        let session = stores.create("first", Default::default())?;
        let other = stores.create("second", Default::default())?;
        let raw = json!({"results":[{"instructions":"完整内容\r\n".repeat(2400)}]}).to_string();
        let preview = record(&session, "skill", "Skill", &raw)?;
        let path = saved(&preview);
        let cwd = root.path().to_str().unwrap();
        let input = json!({"file_path":path,"saved_output":true});
        let recover = |owner| execute_bound(input.clone(), cwd, owner);
        assert_eq!(recover(Some(&session))?["content"], raw);
        assert!(session.check_file_write(Path::new(path)).is_err());
        assert!(recover(None).is_err());
        // Even a model-visible, verbatim copy of the preview is not proof.
        let forged = json!({"content":preview}).to_string();
        assert_eq!(record(&other, "forged", "Grep", &forged)?, preview);
        assert!(recover(Some(&other))
            .unwrap_err()
            .to_string()
            .contains(UNAVAILABLE));
        assert!(read(&session, &format!("{cwd}/config/settings.json"), cwd).is_err());
        let traversal = Path::new(path)
            .parent()
            .unwrap()
            .join("../tool-outputs")
            .join(Path::new(path).file_name().unwrap());
        assert!(read(&session, traversal.to_str().unwrap(), cwd).is_err());
        fs::write(path, "replaced")?;
        assert!(recover(Some(&session))
            .unwrap_err()
            .to_string()
            .contains("changed"));
        fs::remove_file(path)?;
        assert!(recover(Some(&session)).is_err());
        #[cfg(unix)]
        {
            let outside = root.path().join("unrelated");
            fs::write(&outside, raw)?;
            std::os::unix::fs::symlink(outside, path)?;
            assert!(recover(Some(&session)).is_err());
        }
        Ok(())
    }

    #[test]
    fn saved_output_recovers_search_groups_and_projected_text() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stores = Stores::open(root.path())?;
        let session = stores.create("search", Default::default())?;
        let cwd = root.path().to_str().unwrap();
        let body = "search result\n".repeat(2000);
        let result = crate::tools::search::join(
            &[json!({"pattern":"term"})],
            vec![Ok(json!({"content":body}))],
            Some(root.path()),
        )?;
        let preview = record(&session, "search", "Grep", &result.to_string())?;
        assert!(read(&session, saved(&preview), cwd)?.ends_with(&body));
        let raw = json!({"stdout":"QUJD".repeat(8000)}).to_string();
        let preview = record(&session, "projected", "Bash", &raw)?;
        let path = preview
            .split_once("; full text: ")
            .unwrap()
            .1
            .split_once(", line ")
            .unwrap()
            .0;
        assert_eq!(read(&session, path, cwd)?, raw);
        let other = stores.create("unrelated", Default::default())?;
        assert!(read(&other, path, cwd).is_err());
        Ok(())
    }

    #[test]
    fn saved_output_refuses_oversize_instead_of_truncating() -> Result<()> {
        let root = tempfile::tempdir()?;
        let session = Stores::open(root.path())?.create("large", Default::default())?;
        let preview = record(&session, "large", "Skill", &"x".repeat(LIMIT + 1))?;
        let error = read(&session, saved(&preview), root.path().to_str().unwrap()).unwrap_err();
        assert!(error.to_string().contains("1 MiB"), "{error}");
        Ok(())
    }

    #[tokio::test]
    async fn saved_output_validates_spooled_bash_streams() -> Result<()> {
        let root = tempfile::tempdir()?;
        let session = Stores::open(root.path())?.create("shell", Default::default())?;
        let cwd = root.path().to_str().unwrap();
        let body = "some command output\n".repeat(1500);
        fs::write(
            root.path().join("input.txt"),
            format!("{body}beyond disk cap"),
        )?;
        let pending = crate::tools::bash_spill::Pending::new(root.path(), body.len());
        let raw = pending
            .scope(crate::tools::tool_bash_async(
                json!({"shell":"brush","command":"cat input.txt"}),
                cwd,
            ))
            .await?;
        let metadata = CommandMetadata::SavedBash {
            capture: None,
            streams: pending.save(),
        };
        model_output::save_metadata(root.path(), "command", &metadata)?;
        let view = record(&session, "command", "Bash", &raw.to_string())?;
        let file = saved(&view);
        assert_eq!(read(&session, file, cwd)?, body);
        fs::write(file, "x".repeat(body.len()))?;
        assert!(read(&session, file, cwd).is_err());
        Ok(())
    }
}
