//! Report the files an ordinary foreground Bash command left changed.
use super::*;
use crate::services::observed_changes::{self, Before, Change, FIELD};
use crate::tools::background_shell::BATCH_ENTRY;
use crate::tools::file_change::digest;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Adds a host field to a Bash result, which reports a failure as JSON too.
pub(super) fn with_field(result: Result<Value>, key: &str, field: Value) -> Result<Value> {
    match result {
        Ok(mut value) => {
            value[key] = field;
            Ok(value)
        }
        Err(error) => {
            let mut value = parsed(&error)
                .unwrap_or_else(|| json!({"success":false,"stderr":error.to_string()}));
            value[key] = field;
            Err(anyhow!(value.to_string()))
        }
    }
}

fn parsed(error: &anyhow::Error) -> Option<Value> {
    serde_json::from_str::<Value>(&error.to_string())
        .ok()
        .filter(Value::is_object)
}

/// Paths written by native file commands, with the content they left. Those
/// have a receipt; only a later change by something else is worth a report.
fn native_writes<'a>(result: &'a Value, found: &mut HashMap<PathBuf, &'a str>) {
    for row in result["results"].as_array().into_iter().flatten() {
        native_writes(row, found);
    }
    for receipt in result["file_tool_results"].as_array().into_iter().flatten() {
        let result = &receipt["result"];
        let mut add = |path: &Value, baseline: &'a Value| {
            if let Some((path, after)) = path.as_str().zip(baseline["after"].as_str()) {
                if let Ok(path) = Path::new(path).canonicalize() {
                    found.insert(path, after);
                }
            }
        };
        let change = &result["file_change"];
        add(&change["path"], &change["baseline"]);
        for entry in result["applied"].as_array().into_iter().flatten() {
            let to = if entry["destination"].is_string() {
                "destination"
            } else {
                "path"
            };
            add(&entry[to], &entry["baseline"]);
        }
    }
}

impl ToolLoopExecutor {
    /// Scripts consume their results themselves, and a batch reports as a whole.
    pub(super) async fn files_before(&self, name: &str, inputs: &[&Value]) -> Option<Before> {
        if self.remote.is_some()
            || self.read_only_shell
            || self.turn_writes.in_job()
            || BATCH_ENTRY.try_with(|_| ()).is_ok()
        {
            return None;
        }
        let commands: Vec<(&str, PathBuf)> = inputs
            .iter()
            .filter(|input| is_foreground_bash_call(name, input))
            .filter_map(|input| {
                let command = input["command"].as_str()?;
                Some((command, self.recovery_cwd(name, input).into()))
            })
            .collect();
        if commands.is_empty() {
            return None;
        }
        let commands: Vec<_> = commands
            .iter()
            .map(|(c, cwd)| (*c, cwd.as_path()))
            .collect();
        Some(observed_changes::before(&commands).await).filter(|before| !before.is_empty())
    }

    pub(super) async fn file_changes(
        &self,
        before: Option<Before>,
        result: &Value,
    ) -> Option<Value> {
        let (mut changes, omitted) = before?.changes().await;
        let mut written = HashMap::new();
        native_writes(result, &mut written);
        changes.retain(|change| {
            let after = change.after.as_deref().map(digest);
            after.is_none() || written.get(&change.path).copied() != after.as_deref()
        });
        let root = Path::new(self.tool_root());
        let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        observed_changes::report(
            &changes,
            omitted,
            &root,
            |path| self.may_show(path),
            |change| self.record_shown(change),
        )
    }

    pub(super) async fn with_file_changes(
        &self,
        before: Option<Before>,
        result: Result<Value>,
    ) -> Result<Value> {
        let failure = result.as_ref().err().and_then(parsed);
        let value = result
            .as_ref()
            .ok()
            .or(failure.as_ref())
            .unwrap_or(&Value::Null);
        match self.file_changes(before, value).await {
            Some(changes) => with_field(result, FIELD, changes),
            None => result,
        }
    }

    /// The shell may read more than the Read rules allow; do not print that.
    pub(super) fn may_show(&self, path: &Path) -> bool {
        self.permission_manager.as_ref().is_none_or(|manager| {
            let input = json!({"file_path":dunce::simplified(path)});
            let decision = self.evaluate_tool_input(manager, "Read", &input);
            matches!(decision.result, PermissionResult::Granted)
        })
    }

    /// The model had read the old version and gets every changed line, so its
    /// next Edit does not need another Read.
    fn record_shown(&self, change: &Change) {
        let (Some(session), Some(before), Some(after)) =
            (&self.file_state.session, &change.before, &change.after)
        else {
            return;
        };
        if change.updates_a_read() {
            let done = session.advance_file_read(&change.path, &digest(before), &digest(after));
            if let Err(error) = done {
                tracing::debug!(%error, "Could not advance a file read");
            }
        }
    }
}
