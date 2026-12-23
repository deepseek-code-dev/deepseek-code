//! Write receipts stay with the tool batch that produced them. Replaying
//! history must never seed the next turn's list of changed files.
use serde_json::Value;
use std::path::Path;

mod journal;
mod projects;

const MAX_PATHS: usize = 16;
const MAX_BYTES: usize = 1024;

#[derive(Default)]
pub(super) struct Reminders {
    pub(super) receipt: Option<String>,
    // A project index is read under the current grants, not a durable receipt.
    pub(super) index: Option<String>,
}

#[derive(Default)]
pub(super) struct TurnWrites {
    paths: Vec<String>,
    omitted: bool,
    sent: usize,
    sent_omitted: bool,
    boundary: Option<String>,
    projects: Option<projects::Projects>,
    /// Set in a ToolScript owner, whose writes belong to the launching turn.
    journal: Option<journal::Writer>,
    /// ToolScript jobs started in this turn.
    jobs: Vec<journal::Reader>,
}

/// The files a ToolScript job changed, bounded like a turn's own receipt, and
/// whether some were left out.
pub(in crate::native_engine) fn job_files(job: &Path, workspace: &str) -> (Vec<String>, bool) {
    let mut writes = TurnWrites::default();
    writes.follow_job(job);
    writes.poll_jobs(workspace);
    (writes.paths, writes.omitted)
}

impl super::ToolLoopExecutor {
    /// Records this executor's file receipts for the turn that started the job.
    pub(in crate::native_engine) fn with_job_receipts(mut self, job: &Path) -> Self {
        self.turn_writes.journal = Some(journal::Writer::new(job));
        self
    }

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
    pub(super) fn follow_job(&mut self, job: &Path) {
        self.jobs.push(journal::Reader::new(job));
    }

    /// Takes over the receipts of this turn's jobs, finished or still running.
    fn poll_jobs(&mut self, workspace: &str) {
        let entries: Vec<_> = self.jobs.iter_mut().flat_map(|job| job.poll()).collect();
        for entry in entries {
            if entry.written {
                self.add(&entry.path, workspace);
            } else {
                self.note(&entry.path, false);
            }
        }
    }

    fn note(&mut self, path: &Value, written: bool) {
        if let Some(projects) = &mut self.projects {
            projects.observe(path, written);
        }
        if let Some(journal) = &mut self.journal {
            journal.append(path, written);
        }
    }

    pub(super) fn reset(&mut self) {
        let mut projects = self.projects.take();
        if let Some(projects) = &mut projects {
            projects.clear();
        }
        *self = Self {
            projects,
            journal: self.journal.take(),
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
            if let Some(files) = result["files"].as_array() {
                for file in files.iter().filter(|file| file["ok"] == true) {
                    self.note(&file["file_path"], false);
                }
            } else {
                self.note(&input["file_path"], false);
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
        self.note(path, true);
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
    pub(super) fn reminders(&mut self, boundary: Option<&str>, workspace: &str) -> Reminders {
        self.poll_jobs(workspace);
        if self.boundary.as_deref() != boundary {
            self.boundary = boundary.map(str::to_owned);
            self.sent = 0;
            self.sent_omitted = false;
            if let Some(projects) = &mut self.projects {
                projects.restore();
            }
        }
        let mut reminders = self
            .projects
            .as_mut()
            .map(projects::Projects::reminders)
            .unwrap_or_default();
        if self.sent == self.paths.len() && self.sent_omitted == self.omitted {
            return reminders;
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
            "<system-reminder>\nDirect file writes this turn (newly reported paths): [{paths}]{note}. This receipt belongs only to the turn above, not later turns.{scope}\n</system-reminder>"
        );
        if let Some(advice) = reminders.receipt {
            text.push('\n');
            text.push_str(&advice);
        }
        reminders.receipt = Some(text);
        reminders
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
        assert!(writes.reminders(None, "root").receipt.is_none());
        writes.observe("Edit", &result, "root");
        let first = writes.reminders(None, "root").receipt.unwrap();
        assert!(first.contains("\"file\"") && first.contains("pre-existing"));
        writes.observe("Write", &result, "root");
        assert!(writes.reminders(None, "root").receipt.is_none());
        writes.observe("ApplyPatch", &result, "root");
        let more = writes.reminders(None, "root").receipt.unwrap();
        assert!(more.contains(r#"["old", "new", "deleted"]"#));
        assert!(!more.contains("skip"));
        let restored = writes.reminders(Some("cut"), "root").receipt.unwrap();
        assert!(restored.contains(r#"["file", "old", "new", "deleted"]"#));
        assert!(writes.reminders(Some("cut"), "root").receipt.is_none());
    }

    #[test]
    fn a_turn_takes_over_the_receipts_of_its_toolscript_jobs() {
        let job = tempfile::tempdir().unwrap();
        let patch = json!({"success":true,"applied":[{"path":"root/a"},{"path":"/other/b"}]});
        let mut owner = TurnWrites::default();
        owner.journal = Some(journal::Writer::new(job.path()));
        owner.observe_receipt(
            "Read",
            &json!({"file_path":"root/seen"}),
            &json!({}),
            "root",
        );
        owner.observe_receipt("ApplyPatch", &Value::Null, &patch, "root");
        owner.observe_receipt("ApplyPatch", &Value::Null, &patch, "root");
        let failed = json!({"success":false,"file_change":{"path":"root/no"}});
        owner.observe_receipt("Edit", &Value::Null, &failed, "root");

        let mut turn = TurnWrites::default();
        turn.add(&json!("root/a"), "root");
        turn.follow_job(job.path());
        let text = turn.reminders(None, "root").receipt.unwrap();
        assert!(text.contains(r#"["a", "/other/b"]"#), "{text}");
        assert!(turn.reminders(None, "root").receipt.is_none());

        // A job in the background reports later writes while the turn goes on.
        let late = json!({"success":true,"file_change":{"path":"root/late"}});
        owner.observe_receipt("Write", &Value::Null, &late, "root");
        let text = turn.reminders(None, "root").receipt.unwrap();
        assert!(text.contains(r#"["late"]"#), "{text}");
        // The next turn starts empty, but the job's own result keeps the list.
        turn.reset();
        assert!(turn.reminders(None, "root").receipt.is_none());
        let (files, omitted) = job_files(job.path(), "root");
        assert_eq!(files, [r#""a""#, r#""/other/b""#, r#""late""#]);
        assert!(!omitted);
    }

    #[test]
    fn an_unfinished_journal_line_is_read_once_it_is_complete() {
        use std::io::Write as _;
        let job = tempfile::tempdir().unwrap();
        let mut file = std::fs::File::create(job.path().join("files.jsonl")).unwrap();
        let mut reader = journal::Reader::new(job.path());
        file.write_all(br#"{"path":"a","wri"#).unwrap();
        assert!(reader.poll().is_empty());
        file.write_all(b"tten\":true}\n").unwrap();
        let entries = reader.poll();
        assert!(entries.len() == 1 && entries[0].written && entries[0].path == "a");
        assert!(reader.poll().is_empty());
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
        let text = writes.reminders(None, "root").receipt.unwrap();
        assert_eq!(text.matches("</system-reminder>").count(), 1);
        assert!(text.contains("paths omitted") && !text.contains('长'));
        assert_eq!(writes.paths.len(), MAX_PATHS);
    }
}
