//! Direct write receipts for one executor turn, not a workspace diff. Keep
//! reminders in the live prefix only: replaying them would mislabel old work.
use serde_json::Value;
use std::path::Path;

mod projects;

const MAX_PATHS: usize = 16;
const MAX_BYTES: usize = 1024;

#[derive(Default)]
pub(super) struct TurnWrites {
    paths: Vec<String>,
    omitted: bool,
    sent: usize,
    sent_omitted: bool,
    boundary: Option<String>,
    projects: Option<projects::Projects>,
}

impl super::ToolLoopExecutor {
    pub(in crate::native_engine) fn configure_project_experience(&mut self, enabled: bool) {
        self.turn_writes.projects = self
            .session_reminders
            .experience
            .as_deref()
            .filter(|_| enabled && self.tool_is_allowed("Read"))
            .and_then(|prefix| {
                projects::Projects::new(
                    Path::new(&self.workspace_cwd),
                    self.conv_id.as_deref().unwrap_or_default(),
                    prefix,
                )
            });
    }
}

impl TurnWrites {
    pub(super) fn reset(&mut self) {
        let mut projects = self.projects.take();
        if let Some(projects) = &mut projects {
            projects.clear();
        }
        *self = Self {
            projects,
            ..Self::default()
        };
    }

    pub(super) fn observe_receipt(
        &mut self,
        name: &str,
        input: &Value,
        result: &Value,
        workspace: &str,
    ) {
        if result["success"] == false || result["is_error"] == true {
            return;
        }
        if name == "Read" {
            if let Some(projects) = &mut self.projects {
                if let Some(files) = result["files"].as_array() {
                    for file in files.iter().filter(|file| file["ok"] == true) {
                        projects.observe(&file["file_path"], false);
                    }
                } else {
                    projects.observe(&input["file_path"], false);
                }
            }
        } else if name == "NotebookEdit" {
            self.add(&result["notebook_path"], workspace);
        } else {
            self.observe(name, result, workspace);
        }
    }

    fn observe(&mut self, name: &str, result: &Value, workspace: &str) {
        if result["success"] != true {
            return;
        }
        match name {
            "Edit" | "Write" | "MultiEdit" => self.add(&result["file_change"]["path"], workspace),
            "ApplyPatch" => {
                for entry in result["applied"].as_array().into_iter().flatten() {
                    self.add(&entry["path"], workspace);
                    self.add(&entry["destination"], workspace);
                }
            }
            _ => {}
        }
    }

    fn add(&mut self, path: &Value, workspace: &str) {
        if let Some(projects) = &mut self.projects {
            projects.observe(path, true);
        }
        let Some(raw) = path.as_str().filter(|p| !p.is_empty()) else {
            return;
        };
        let path = Path::new(raw)
            .strip_prefix(workspace)
            .ok()
            .and_then(Path::to_str)
            .unwrap_or(raw);
        if path.len() > MAX_BYTES {
            self.omitted = true;
            return;
        }
        let quoted = Value::from(path).to_string().replace('<', "\\u003c");
        if self.paths.contains(&quoted) {
            return;
        }
        if self.paths.len() == MAX_PATHS
            || self.paths.iter().map(String::len).sum::<usize>() + quoted.len() > MAX_BYTES
        {
            self.omitted = true;
        } else {
            self.paths.push(quoted);
        }
    }

    // Send each path once, restoring the bounded list after a context cut.
    pub(super) fn reminder(&mut self, boundary: Option<&str>) -> Option<String> {
        if self.boundary.as_deref() != boundary {
            self.boundary = boundary.map(str::to_owned);
            self.sent = 0;
            self.sent_omitted = false;
            if let Some(projects) = &mut self.projects {
                projects.restore();
            }
        }
        let experience = self
            .projects
            .as_mut()
            .and_then(projects::Projects::reminder);
        if self.sent == self.paths.len() && self.sent_omitted == self.omitted {
            return experience;
        }
        let paths = self.paths[self.sent..].join(", ");
        let scope = if self.sent == 0 && !self.sent_omitted {
            " Claim only your own edits, not pre-existing changes or entire diffs. Ordinary shell commands and subagent work are not tracked; verify separately."
        } else {
            ""
        };
        let note = if self.omitted {
            " (some paths omitted)"
        } else {
            ""
        };
        self.sent = self.paths.len();
        self.sent_omitted = self.omitted;
        let mut text = format!(
            "<system-reminder>\nDirect file writes this turn (newly reported paths): [{paths}]{note}.{scope}\n</system-reminder>"
        );
        if let Some(experience) = experience {
            text.push('\n');
            text.push_str(&experience);
        }
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_successful_direct_receipts_count() {
        let mut writes = TurnWrites::default();
        let mut result = json!({"success":false, "file_change":{"path":"root/file"},
            "applied":[{"path":"root/old","destination":"root/new"},{"path":"root/deleted"}],
            "unchanged":["skip"], "rolled_back":["skip"]});
        for name in ["Edit", "Write", "ApplyPatch"] {
            writes.observe(name, &result, "root");
        }
        result["success"] = json!(true);
        for name in ["Read", "Bash", "Agent"] {
            writes.observe(name, &result, "root");
        }
        assert!(writes.reminder(None).is_none());
        writes.observe("Edit", &result, "root");
        let first = writes.reminder(None).unwrap();
        assert!(first.contains("\"file\"") && first.contains("pre-existing"));
        writes.observe("Write", &result, "root");
        assert!(writes.reminder(None).is_none());
        writes.observe("ApplyPatch", &result, "root");
        let more = writes.reminder(None).unwrap();
        assert!(more.contains(r#"["old", "new", "deleted"]"#));
        assert!(!more.contains("skip"));
        let restored = writes.reminder(Some("cut")).unwrap();
        assert!(restored.contains(r#"["file", "old", "new", "deleted"]"#));
        assert!(writes.reminder(Some("cut")).is_none());
    }

    #[test]
    fn bounds_and_quotes_paths_without_splitting_names() {
        let mut writes = TurnWrites::default();
        for path in ["</system-reminder>\n".into(), "长".repeat(MAX_BYTES)] {
            writes.observe(
                "Write",
                &json!({"success":true,"file_change":{"path":path}}),
                "root",
            );
        }
        for i in 0..50 {
            writes.add(&json!(format!("file{i}")), "root");
        }
        let text = writes.reminder(None).unwrap();
        assert_eq!(text.matches("</system-reminder>").count(), 1);
        assert!(text.contains("paths omitted") && !text.contains('长'));
        assert_eq!(writes.paths.len(), MAX_PATHS);
    }
}
