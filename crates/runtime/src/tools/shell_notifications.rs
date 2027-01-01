//! Durable, session-local notification claims for managed shell completion.
use anyhow::Result;
use std::path::Path;

pub(crate) const MISSING_PATH_NOTICE: &str = "Check relative paths: foreground Bash calls keep their directory; explicit background calls default to the workspace root. Use `cwd` relative to the workspace root for a one-off call, or `cd` to switch directories.";

pub(crate) fn missing_path(output: &serde_json::Value, command: &str) -> bool {
    // Maven sends reactor errors to stdout, including when launched after exports.
    if command.split_whitespace().any(|word| {
        matches!(
            word.rsplit(['/', '\\']).next(),
            Some("mvn" | "mvnw" | "mvn.cmd" | "mvnw.cmd")
        )
    }) && ["stdout", "stderr"].iter().any(|key| {
        output[*key].as_str().is_some_and(|text| {
            text.contains("Could not find the selected project in the reactor:")
                || text.contains("there is no POM in this directory")
        })
    }) {
        return true;
    }
    let Some(stderr) = output["stderr"].as_str() else {
        return false;
    };
    if stderr.contains("No such file or directory") {
        return true;
    }
    // A failed repo probe (rev-parse, explicit -C, fallback) does not imply
    // that the caller expected to work in a repository here.
    let mut words = command.split_whitespace();
    let git_operation = words.next() == Some("git")
        && matches!(
            words.next(),
            Some(
                "status"
                    | "diff"
                    | "log"
                    | "add"
                    | "commit"
                    | "push"
                    | "pull"
                    | "fetch"
                    | "branch"
                    | "checkout"
                    | "switch"
                    | "merge"
                    | "rebase"
            )
        )
        && !command.contains("||");
    stderr.lines().any(|line| {
        let line = line.trim();
        (line.starts_with("error: could not find `Cargo.toml` in ")
            && line.ends_with("or any parent directory"))
            || (git_operation && line.starts_with("fatal: not a git repository ("))
            || line
                .strip_prefix("npm error ")
                .or_else(|| line.strip_prefix("npm ERR! "))
                .is_some_and(|detail| {
                    detail.starts_with("enoent ")
                        && detail.contains("ENOENT")
                        && detail.contains("package.json")
                })
    })
}

pub(crate) const MASKED_FAILURE_NOTICE: &str = "Bash exited 0, but output contains a failure marker. Check the earlier step or pipeline and actual test counts before reporting success.";

/// A pipeline or trailing command can mask an earlier failure. Inspect only the
/// captured streams; never insert their contents into a task notification.
pub(crate) fn masked_failure(command: &str, value: &serde_json::Value) -> bool {
    use crate::performance::command_lines::build_progress::{plain, records};
    value["exit_code"] == 0
        && command.contains([';', '\n', '|'])
        && ["stderr", "stdout"].iter().any(|key| {
            value[*key].as_str().is_some_and(|stream| {
                records(stream).any(|line| {
                    let line = plain(line);
                    matches!(
                        line.as_ref(),
                        "BUILD FAILED" | "BUILD FAILURE" | "[INFO] BUILD FAILURE"
                    ) || line.starts_with("test result: FAILED.")
                        || line.starts_with("error: could not compile `")
                        || line.ends_with(": command not found")
                })
            })
        })
}

/// A managed shell that finished since the last collection.
#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    pub id: String,
    pub subject: String,
    /// completed, failed or cancelled.
    pub status: String,
    pub exit_code: Option<i64>,
    pub no_failure: Option<&'static str>,
    pub output_file: std::path::PathBuf,
    /// Set when both streams have something to read.
    pub stderr_file: Option<std::path::PathBuf>,
    pub missing_path: bool,
    pub masked_failure: bool,
}

impl Finished {
    /// The line shown when it finishes, as in the reference CLI:
    /// `Background command "build" completed (exit code 0)`.
    pub fn summary(&self) -> String {
        let code = self
            .exit_code
            .map(|code| format!(" (exit code {code})"))
            .unwrap_or_default();
        match (self.status.as_str(), self.no_failure) {
            ("cancelled", _) => format!("Background command \"{}\" was stopped", self.subject),
            ("completed", Some(reason)) => format!(
                "Background command \"{}\" completed{code}: {reason}",
                self.subject
            ),
            (status, _) => format!("Background command \"{}\" {status}{code}", self.subject),
        }
    }

    /// What the model reads, in the reference CLI's notification format.
    pub fn notification(&self) -> String {
        // Keep the task envelope intact for queue delivery and replay.
        let reminder = if self.missing_path {
            format!("<system-reminder>\n{MISSING_PATH_NOTICE}\n</system-reminder>\n")
        } else if self.masked_failure {
            format!("<system-reminder>\n{MASKED_FAILURE_NOTICE}\n</system-reminder>\n")
        } else {
            String::new()
        };
        let stderr = self
            .stderr_file
            .as_ref()
            .map(|path| format!("<stderr-file>{}</stderr-file>\n", path.display()))
            .unwrap_or_default();
        format!(
            "{NOTIFICATION_START}\n<task-id>{}</task-id>\n<output-file>{}</output-file>\n{stderr}<status>{}</status>\n<summary>{}</summary>\n{reminder}</task-notification>",
            self.id,
            self.output_file.display(),
            self.status,
            self.summary()
        )
    }
}

/// Every task notification starts with this tag.
pub const NOTIFICATION_START: &str = "<task-notification>";

/// The `<summary>` of a task notification, for display.
pub fn notification_summary(text: &str) -> Option<&str> {
    let rest = text.strip_prefix(NOTIFICATION_START)?;
    let start = rest.find("<summary>")? + "<summary>".len();
    let end = rest[start..].find("</summary>")? + start;
    Some(&rest[start..end])
}

/// Marks one finished managed shell as already reported. A TaskGet that
/// returned the final snapshot claims the task, so the same completion does not
/// wake a second turn.
pub fn claim(root: &Path, session: &str, task_id: &str) -> Result<()> {
    let session = uuid::Uuid::parse_str(session)?.to_string();
    let path = root
        .join("data/session-tasks")
        .join(format!("{session}.sqlite3"));
    if !path.exists() {
        return Ok(());
    }
    let connection = rusqlite::Connection::open(path)?;
    connection.busy_timeout(std::time::Duration::from_millis(250))?;
    crate::db::peripheral_schemas::init_peripheral_schema(
        &connection,
        crate::db::peripheral_schemas::SHELL_NOTIFICATION_CLAIMS_LEGACY_TABLES,
        crate::db::peripheral_schemas::SHELL_NOTIFICATION_CLAIMS_SCHEMA_SQL,
    )?;
    connection.execute(
        "INSERT OR IGNORE INTO deepseek_code_shell_notification_claims(task_id) VALUES(?1)",
        [task_id],
    )?;
    Ok(())
}

/// Keep stdout as the primary log unless only stderr has something to read;
/// name stderr as well when both do. Use the actual log files, not the bounded
/// previews in the task record.
fn log_files(directory: &Path) -> (std::path::PathBuf, Option<std::path::PathBuf>) {
    let nonempty = |path: &Path| {
        path.symlink_metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    };
    let stdout = directory.join("stdout.log");
    let stderr = Some(directory.join("stderr.log")).filter(|path| nonempty(path));
    match stderr {
        Some(stderr) if !nonempty(&stdout) => (stderr, None),
        stderr => (stdout, stderr),
    }
}

/// Claims every managed shell and background script of the session that
/// finished since the last call; each is returned exactly once, across processes.
pub fn collect_finished(root: &Path, session: &str) -> Result<Vec<Finished>> {
    let session = uuid::Uuid::parse_str(session)?.to_string();
    let path = root
        .join("data/session-tasks")
        .join(format!("{session}.sqlite3"));
    if !path.exists() {
        return Ok(vec![]);
    }
    let mut connection = rusqlite::Connection::open(path)?;
    // The caller polls about once a second; waiting longer would freeze its loop.
    connection.busy_timeout(std::time::Duration::from_millis(250))?;
    let tx = match connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        // Another writer holds the database; the next poll claims these shells.
        Err(rusqlite::Error::SqliteFailure(error, _))
            if matches!(
                error.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) =>
        {
            return Ok(vec![]);
        }
        Err(error) => return Err(error.into()),
    };
    crate::db::peripheral_schemas::init_peripheral_schema(
        &tx,
        crate::db::peripheral_schemas::SHELL_NOTIFICATION_CLAIMS_LEGACY_TABLES,
        crate::db::peripheral_schemas::SHELL_NOTIFICATION_CLAIMS_SCHEMA_SQL,
    )?;
    let tasks = {
        let mut statement = tx.prepare("SELECT deepseek_code_tasks.id, json_extract(body,'$.subject'), json_extract(body,'$.status'), json_extract(body,'$.output'), json_extract(body,'$.metadata.log_dir'), json_extract(body,'$.metadata.command'), json_extract(body,'$.metadata.toolscript_job') FROM deepseek_code_tasks WHERE NOT EXISTS (SELECT 1 FROM deepseek_code_shell_notification_claims c WHERE c.task_id=deepseek_code_tasks.id) AND (json_extract(body,'$.metadata.managed_shell')=1 OR json_extract(body,'$.metadata.toolscript_job')=1) AND json_extract(body,'$.status') IN ('completed','failed','cancelled') ORDER BY deepseek_code_tasks.rowid")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<bool>>(6)?.unwrap_or(false),
            ))
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut finished = Vec::new();
    for (id, subject, status, output, log_dir, command, script) in tasks {
        let id = uuid::Uuid::parse_str(&id)?.to_string();
        let base = root.join("tasks/shell").join(&session);
        let script = if script {
            // One that ended inside its own call was reported there.
            let Some(notice) = crate::native_engine::toolscript_job::notice(root, &id) else {
                continue;
            };
            Some(notice)
        } else if base.join(&id).is_dir() {
            None
        } else {
            continue;
        };
        if tx.execute(
            "INSERT OR IGNORE INTO deepseek_code_shell_notification_claims(task_id) VALUES(?1)",
            [&id],
        )? == 0
        {
            continue;
        }
        let subject: String = script
            .as_ref()
            .map(|(subject, _)| subject.as_str())
            .or(subject.as_deref())
            .unwrap_or("Background shell")
            .chars()
            .filter(|ch| !ch.is_control() && !matches!(ch, '<' | '>' | '"'))
            .take(160)
            .collect();
        let output = output.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
        let exit_code = output
            .as_ref()
            .and_then(|value| value["exit_code"].as_i64());
        let no_failure = output.as_ref().and_then(|value| {
            crate::tools::brush_shell::no_match::explanation(
                exit_code?,
                value["no_failure"].as_str()?,
            )
        });
        let missing_path = status == "failed"
            && output
                .as_ref()
                .is_some_and(|value| missing_path(value, command.as_deref().unwrap_or_default()));
        let masked_failure = status == "completed"
            && output
                .as_ref()
                .is_some_and(|value| masked_failure(command.as_deref().unwrap_or_default(), value));
        let directory = match log_dir
            .filter(|name| name.starts_with("fg-") && uuid::Uuid::parse_str(&name[3..]).is_ok())
        {
            Some(name) => base.join(name),
            None => base.join(&id),
        };
        let (output_file, stderr_file) = match script {
            Some((_, output)) => (output, None),
            None => log_files(&directory),
        };
        finished.push(Finished {
            id,
            subject,
            status,
            exit_code,
            no_failure,
            output_file,
            stderr_file,
            missing_path,
            masked_failure,
        });
    }
    tx.commit()?;
    Ok(finished)
}

pub fn collect_completed(root: &Path, session: &str) -> Result<Vec<String>> {
    Ok(collect_finished(root, session)?
        .into_iter()
        .map(|task| {
            format!(
                "Background shell {}: {}\n  /tasks show {}",
                task.status, task.subject, task.id
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notifications_follow_the_reference_format() {
        let task = Finished {
            id: "t1".into(),
            subject: "Wait then print".into(),
            status: "completed".into(),
            exit_code: Some(0),
            no_failure: None,
            output_file: "/d/stdout.log".into(),
            stderr_file: None,
            missing_path: false,
            masked_failure: false,
        };
        assert_eq!(
            task.summary(),
            "Background command \"Wait then print\" completed (exit code 0)"
        );
        let text = task.notification();
        assert!(
            text.starts_with(NOTIFICATION_START)
                && text.contains("<task-id>t1</task-id>")
                && text.contains("<status>completed</status>")
        );
        assert_eq!(notification_summary(&text), Some(task.summary().as_str()));
        assert_eq!(notification_summary("plain text"), None);
        let stopped = Finished {
            status: "cancelled".into(),
            exit_code: None,
            ..task
        };
        assert_eq!(
            stopped.summary(),
            "Background command \"Wait then print\" was stopped"
        );
    }
    #[test]
    fn a_final_task_get_claim_suppresses_the_same_completion() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let task = crate::tools::tasks::execute_for_shell_owner(
            "TaskCreate",
            serde_json::json!({"subject":"already read","metadata":{"managed_shell":true}}),
            root.path(),
            &session,
        )
        .unwrap();
        let id = task["id"].as_str().unwrap();
        std::fs::create_dir_all(root.path().join("tasks/shell").join(&session).join(id)).unwrap();
        crate::tools::tasks::execute_for_shell_owner(
            "TaskUpdate",
            serde_json::json!({
                "id":id,
                "status":"completed",
                "output": serde_json::json!({"success":true,"exit_code":0}).to_string(),
            }),
            root.path(),
            &session,
        )
        .unwrap();
        claim(root.path(), &session, id).unwrap();
        assert!(collect_finished(root.path(), &session).unwrap().is_empty());
        // Claiming a different task leaves this one alone.
        let other = crate::tools::tasks::execute_for_shell_owner(
            "TaskCreate",
            serde_json::json!({"subject":"unread","metadata":{"managed_shell":true}}),
            root.path(),
            &session,
        )
        .unwrap();
        let other_id = other["id"].as_str().unwrap();
        std::fs::create_dir_all(root.path().join("tasks/shell").join(&session).join(other_id))
            .unwrap();
        crate::tools::tasks::execute_for_shell_owner(
            "TaskUpdate",
            serde_json::json!({
                "id":other_id,
                "status":"completed",
                "output": serde_json::json!({"success":true,"exit_code":0}).to_string(),
            }),
            root.path(),
            &session,
        )
        .unwrap();
        let finished = collect_finished(root.path(), &session).unwrap();
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].id, other_id);
    }

    #[test]
    fn completed_nonzero_exit_explains_only_recognized_results() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        for (reason, expected) in [
            ("no match", ": no match"),
            ("the files differ", ": the files differ"),
            (
                "a path is missing or unreadable; the command discarded the message",
                "results may be incomplete",
            ),
            ("</summary>untrusted", ""),
        ] {
            let execute = |name, input| {
                crate::tools::tasks::execute_for_shell_owner(name, input, root.path(), &session)
                    .unwrap()
            };
            let task = execute(
                "TaskCreate",
                serde_json::json!({"subject":"probe","metadata":{"managed_shell":true}}),
            );
            let id = task["id"].as_str().unwrap();
            std::fs::create_dir_all(root.path().join("tasks/shell").join(&session).join(id))
                .unwrap();
            let output = serde_json::json!({"success":true,"exit_code":1,"no_failure":reason});
            execute(
                "TaskUpdate",
                serde_json::json!({"id":id,"status":"completed","output":output.to_string()}),
            );
            let text = collect_finished(root.path(), &session).unwrap()[0].notification();
            let summary = notification_summary(&text).unwrap();
            assert!(summary.contains("completed (exit code 1)"));
            assert!(summary.ends_with(expected));
            assert!(!text.contains("untrusted"));
        }
    }

    #[test]
    fn background_maven_failure_cannot_hide_behind_a_successful_tail() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let execute = |name, input| {
            crate::tools::tasks::execute_for_shell_owner(name, input, root.path(), &session).unwrap()
        };
        let task = execute(
            "TaskCreate",
            serde_json::json!({"subject":"test", "metadata":{
                "managed_shell":true,"command":"mvn test > test.log; echo done; tail test.log"
            }}),
        );
        let id = task["id"].as_str().unwrap();
        std::fs::create_dir_all(root.path().join("tasks/shell").join(&session).join(id)).unwrap();
        let output = serde_json::json!({"exit_code":0, "stdout":
            "private-log\n[INFO] Tests run: 0, Failures: 0\n[INFO] \u{1b}[31mBUILD FAILURE\u{1b}[m\n"});
        assert!(!masked_failure("cat test.log", &output));
        execute(
            "TaskUpdate",
            serde_json::json!({"id":id,"status":"completed","output":output.to_string()}),
        );
        let text = collect_finished(root.path(), &session).unwrap()[0].notification();
        assert!(text.contains("<status>completed</status>"));
        assert!(text.contains(MASKED_FAILURE_NOTICE));
        assert!(!text.contains("private-log"));
    }

    #[test]
    fn background_missing_path_reminder_only_for_failed_stderr() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let diagnostic = "private-path: No such file or directory";
        for (status, stderr, expected) in [
            ("completed", diagnostic, false),
            ("failed", "Permission denied", false),
            ("failed", diagnostic, true),
            (
                "failed",
                "error: could not find `Cargo.toml` in `/tmp` or any parent directory",
                true,
            ),
            (
                "failed",
                "npm error enoent Could not read package.json: Error: ENOENT",
                true,
            ),
            (
                "failed",
                "npm ERR! enoent ENOENT: open '/tmp/package-lock.json'",
                false,
            ),
            (
                "failed",
                "fatal: not a git repository (or any of the parent directories): .git",
                false,
            ),
        ] {
            let execute = |name, input| {
                crate::tools::tasks::execute_for_shell_owner(name, input, root.path(), &session)
                    .unwrap()
            };
            let task = execute(
                "TaskCreate",
                serde_json::json!({"subject":"probe","metadata":{"managed_shell":true}}),
            );
            let id = task["id"].as_str().unwrap();
            std::fs::create_dir_all(root.path().join("tasks/shell").join(&session).join(id))
                .unwrap();
            let output = serde_json::json!({"stdout":diagnostic,"stderr":stderr});
            execute(
                "TaskUpdate",
                serde_json::json!({"id":id,"status":status,"output":output.to_string()}),
            );
            let text = collect_finished(root.path(), &session).unwrap()[0].notification();
            assert_eq!(text.contains("<system-reminder>"), expected);
            assert_eq!(text.contains(MISSING_PATH_NOTICE), expected);
            assert!(!text.contains(diagnostic) && !text.contains(stderr));
            assert!(text.ends_with("</task-notification>"));
        }
    }

    #[test]
    fn maven_directory_notice_checks_both_streams() {
        let output = serde_json::json!({"stdout":"[ERROR] Could not find the selected project in the reactor: backend"});
        assert!(missing_path(
            &output,
            "export JAVA_HOME=/jdk && mvn -pl backend test"
        ));
        assert!(!missing_path(&output, "cat build.log"));
        let output = serde_json::json!({"stderr":"[ERROR] there is no POM in this directory (/tmp)"});
        assert!(missing_path(&output, "./mvnw test"));
        assert!(!missing_path(
            &serde_json::json!({"stdout":"BUILD FAILURE"}),
            "mvn test"
        ));
    }

    #[test]
    fn git_directory_notice_skips_probes_and_explicit_targets() {
        let output = serde_json::json!({"stderr":"fatal: not a git repository (or any of the parent directories): .git"});
        assert!(missing_path(&output, "git diff --check"));
        for command in [
            "git rev-parse --show-toplevel",
            "git -C path status",
            "git status || true",
            "echo git status",
        ] {
            assert!(!missing_path(&output, command));
        }
    }

    #[test]
    fn notification_names_every_log_that_has_content() {
        let root = tempfile::tempdir().unwrap();
        let stdout = root.path().join("stdout.log");
        let stderr = root.path().join("stderr.log");
        assert_eq!(log_files(root.path()), (stdout.clone(), None));
        std::fs::write(&stderr, "diagnostic").unwrap();
        assert_eq!(log_files(root.path()), (stderr.clone(), None));
        std::fs::write(&stdout, "").unwrap();
        assert_eq!(log_files(root.path()), (stderr.clone(), None));
        std::fs::write(&stdout, "result").unwrap();
        assert_eq!(
            log_files(root.path()),
            (stdout.clone(), Some(stderr.clone()))
        );
        std::fs::write(&stderr, "").unwrap();
        assert_eq!(log_files(root.path()), (stdout, None));
    }

    #[test]
    fn notifications_carry_metadata_and_never_the_log_body() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let task = crate::tools::tasks::execute_for_shell_owner(
            "TaskCreate",
            serde_json::json!({"subject":"noisy build","metadata":{"managed_shell":true}}),
            root.path(),
            &session,
        )
        .unwrap();
        let id = task["id"].as_str().unwrap();
        let directory = root.path().join("tasks/shell").join(&session).join(id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("stdout.log"), "LOG_BODY_SENTINEL\n".repeat(200)).unwrap();
        std::fs::write(directory.join("stderr.log"), "ERR_BODY_SENTINEL\n".repeat(200)).unwrap();
        crate::tools::tasks::execute_for_shell_owner(
            "TaskUpdate",
            serde_json::json!({
                "id":id,
                "status":"completed",
                "output": serde_json::json!({"success":true,"exit_code":0}).to_string(),
            }),
            root.path(),
            &session,
        )
        .unwrap();
        let finished = collect_finished(root.path(), &session).unwrap();
        assert_eq!(finished.len(), 1);
        let text = finished[0].notification();
        assert!(text.contains("<task-id>"), "{text}");
        assert!(text.contains("<output-file>"), "{text}");
        assert!(text.contains("<status>completed</status>"), "{text}");
        assert!(!text.contains("LOG_BODY_SENTINEL"), "{text}");
        assert!(!text.contains("ERR_BODY_SENTINEL"), "{text}");
        assert!(text.len() < 1024, "notification length {}", text.len());
        assert!(finished[0].output_file.ends_with("stdout.log"));
        let stderr = directory.join("stderr.log");
        assert!(
            text.contains(&format!(
                "</output-file>\n<stderr-file>{}</stderr-file>\n<status>",
                stderr.display()
            )),
            "{text}"
        );
    }

    #[test]
    fn a_background_script_reports_its_end_once_and_a_foreground_one_never() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let finished_script = |subject: Option<&str>| {
            let task = crate::tools::tasks::execute_for_session(
                "TaskCreate",
                serde_json::json!({"subject":"ToolScript","description":"A ToolScript run","metadata":{"toolscript_job":true}}),
                root.path(),
                &session,
            )
            .unwrap();
            let id = task["id"].as_str().unwrap().to_owned();
            let directory = root.path().join("tasks/toolscript-jobs").join(&id);
            std::fs::create_dir_all(&directory).unwrap();
            if let Some(subject) = subject {
                crate::native_engine::toolscript_job::notify_when_finished(&directory, subject);
            }
            crate::tools::tasks::execute_for_session(
                "TaskUpdate",
                serde_json::json!({"id":id,"status":"failed","output":"script exceeded the 600s execution time limit"}),
                root.path(),
                &session,
            )
            .unwrap();
            id
        };
        finished_script(None);
        let id = finished_script(Some("Upload parts"));
        let read = finished_script(Some("Already read"));
        claim(root.path(), &session, &read).unwrap();
        let finished = collect_finished(root.path(), &session).unwrap();
        assert_eq!(finished.len(), 1, "{finished:?}");
        assert_eq!(finished[0].id, id);
        assert_eq!(
            finished[0].summary(),
            "Background command \"Upload parts\" failed"
        );
        assert!(finished[0].output_file.ends_with(format!("{id}/output.log")));
        assert!(collect_finished(root.path(), &session).unwrap().is_empty());
    }

    #[test]
    fn completion_claim_is_durable_concurrent_and_session_local() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        for status in ["completed", "failed", "cancelled", "running"] {
            let task = crate::tools::tasks::execute_for_shell_owner(
                "TaskCreate",
                serde_json::json!({"subject":status,"metadata":{"managed_shell":true}}),
                root.path(),
                &session,
            )
            .unwrap();
            let id = task["id"].as_str().unwrap();
            std::fs::create_dir_all(root.path().join("tasks/shell").join(&session).join(id))
                .unwrap();
            crate::tools::tasks::execute_for_shell_owner(
                "TaskUpdate",
                serde_json::json!({"id":id,"status":status}),
                root.path(),
                &session,
            )
            .unwrap();
        }
        assert!(
            collect_completed(root.path(), &uuid::Uuid::new_v4().to_string())
                .unwrap()
                .is_empty()
        );
        let notices = std::thread::scope(|scope| {
            let one = scope.spawn(|| collect_completed(root.path(), &session).unwrap());
            let two = scope.spawn(|| collect_completed(root.path(), &session).unwrap());
            [one.join().unwrap(), two.join().unwrap()].concat()
        });
        assert_eq!(notices.len(), 3);
        for status in ["completed", "failed", "cancelled"] {
            assert_eq!(
                notices
                    .iter()
                    .filter(|notice| notice.starts_with(&format!("Background shell {status}:")))
                    .count(),
                1
            );
        }
        assert!(collect_completed(root.path(), &session).unwrap().is_empty());
    }
    #[test]
    fn busy_tick_is_skipped_and_the_next_tick_delivers() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let task = crate::tools::tasks::execute_for_shell_owner(
            "TaskCreate",
            serde_json::json!({"subject":"completed","metadata":{"managed_shell":true}}),
            root.path(),
            &session,
        )
        .unwrap();
        let id = task["id"].as_str().unwrap();
        std::fs::create_dir_all(root.path().join("tasks/shell").join(&session).join(id)).unwrap();
        crate::tools::tasks::execute_for_shell_owner(
            "TaskUpdate",
            serde_json::json!({"id":id,"status":"completed"}),
            root.path(),
            &session,
        )
        .unwrap();

        let holder = rusqlite::Connection::open(
            root.path()
                .join("data/session-tasks")
                .join(format!("{session}.sqlite3")),
        )
        .unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let started = std::time::Instant::now();
        let skipped = collect_completed(root.path(), &session).unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "the busy tick waited {elapsed:?}"
        );
        assert!(skipped.is_empty());
        holder.execute_batch("COMMIT").unwrap();
        let notices = collect_completed(root.path(), &session).unwrap();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].starts_with("Background shell completed:"));
        assert!(collect_completed(root.path(), &session).unwrap().is_empty());
    }
}
