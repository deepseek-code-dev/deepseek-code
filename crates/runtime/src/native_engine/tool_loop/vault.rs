use super::recovery::Fault;
use super::*;
use crate::permissions::PermissionMode;
use deepseek_code_vault::{valid_name, Vault};

const WORKER_NOTICE: &str = "<system-reminder>For this turn only: Vault is unavailable on this worker; lock state unknown. Skip dc-vault, vault:// references and unlock requests. Only the Vault is affected: signing in and other login steps the user asked for stay allowed.</system-reminder>";
const WAIT_NOTICE: &str = "<system-reminder>This turn lacks Vault authorization. Skip dc-vault, vault:// references and unlock requests; they need a new direct local foreground request. Only the Vault is affected: signing in and other login steps the user asked for stay allowed.</system-reminder>";
const FRONTEND_NOTICE: &str = "<system-reminder>This is a local foreground turn. Earlier Vault route restrictions were turn-specific. This does not grant permission or confirm an unlock. Follow the usual Vault checks.</system-reminder>";

// A shell script mentioning the builtin need not run it. Leave substitutions,
// pipelines, redirections, conditional commands and external launches to Brush.
fn direct_query(command: &str) -> bool {
    let command = command.trim_matches([' ', '\t', '\n']);
    if command.contains('\n') {
        return false;
    }
    let mut words = command.split([' ', '\t']).filter(|s| !s.is_empty());
    if words.next() != Some("dc-vault") {
        return false;
    }
    let mut words = words.filter(|s| *s != "--json");
    let verb = words.next();
    let args: Vec<_> = words.take(3).collect();
    args.iter().all(|s| valid_name(s) && !s.starts_with("--"))
        && matches!(
            (verb, args.len()),
            (Some("list" | "audit"), 0 | 1) | (Some("get" | "generate"), 2) | (Some("exists"), 1 | 2)
        )
}

// None defers malformed or ambiguous inputs to Browser's own validation.
fn browser_reference(value: &Value) -> Option<bool> {
    match value {
        Value::String(s) => {
            let Some((_, reference)) = s.split_once("vault://") else {
                return Some(false);
            };
            let (name, field) = reference.split_once('/')?;
            (valid_name(name) && valid_name(field)).then_some(true)
        }
        Value::Array(items) => items
            .iter()
            .try_fold(false, |found, item| Some(found | browser_reference(item)?)),
        Value::Object(items) => items.iter().try_fold(false, |found, (key, item)| {
            if key.contains("vault://") {
                return None;
            }
            Some(found | browser_reference(item)?)
        }),
        _ => Some(false),
    }
}

fn browser_operation(input: &Value) -> Option<bool> {
    let code = input["code"].as_str()?;
    if code.trim().is_empty() || code.len() > 1 << 20 || code.contains("vault://") {
        return None;
    }
    let args = input["args"].as_object()?;
    let reference = browser_reference(&input["args"])?;
    if code.trim() != "browserUse.saveToVault()" {
        return Some(reference);
    }
    let origin = args.get("origin")?.as_str()?;
    let selector = args.get("selector")?.as_str()?;
    Some(
        !reference
            && input
                .as_object()?
                .keys()
                .all(|k| matches!(k.as_str(), "code" | "args" | "description"))
            && args.len() == 4
            && valid_name(args.get("name")?.as_str()?)
            && valid_name(args.get("field")?.as_str()?)
            && reqwest::Url::parse(origin)
                .is_ok_and(|u| u.scheme() == "https" && u.origin().ascii_serialization() == origin)
            && !selector.trim().is_empty()
            && selector.len() <= 512,
    )
}

const GUIDE: &str = "dc-vault";

// This is only a preflight hint. Brush checks the final argv, including
// substitutions, before it decides whether a launch needs credentials.
fn mentions_vault(command: &str) -> bool {
    command.contains("dc-vault")
        || command.split_whitespace().any(|word| {
            !deepseek_code_vault::References::search_prefix_only(word.trim_end_matches(['\'', '"']))
        })
}

impl ToolLoopExecutor {
    /// Names the `dc-vault` skill once when the model uses the Vault without it.
    /// The skill is not in the skill list, so a model may never look for it.
    pub(super) fn remind_vault_guide(&mut self, name: &str, input: &Value) {
        let uses_vault = match name {
            "Bash" => input["command"].as_str().is_some_and(mentions_vault),
            "Browser" => browser_reference(&input["args"]) != Some(false),
            _ => false,
        };
        let call = format!("Skill({{\"skill\": \"{GUIDE}\"}})");
        if !uses_vault
            || self.on_vaultless_worker()
            || self.turn_context.iter().any(|entry| {
                entry.skill.as_ref().is_some_and(|skill| skill.name == GUIDE)
                    || entry.blocks.iter().any(|block| block.contains(&call))
            })
            || self.pending_tool_load_reminders.iter().any(|text| text.contains(&call))
            || !self.model_can_load_skill(GUIDE)
        {
            return;
        }
        self.pending_tool_load_reminders.push(format!(
            "<system-reminder>You are using the Vault without its guide. Before the next Vault step, call `{call}` to load the `{GUIDE}` skill for signing in through Browser args, passing references and saving new credentials.</system-reminder>"
        ));
    }

    pub(super) fn vault_guard(&self, name: &str, input: &Value, id: &str) -> Option<Fault> {
        match name {
            "Bash" if direct_query(input["command"].as_str()?) => {}
            // The browser of a remote host never gets a secret; it says so itself.
            "Browser" if input["host"] != "remote" && browser_operation(input)? => {}
            _ => return None,
        }
        let Some(root) = self.vault_root_for_call(name, input, Some(id)) else {
            // No foreground capability says nothing about the Vault's lock state.
            return Some(self.vault_context_fault());
        };
        Vault::frontend(root)
            .ok()?
            .is_locally_locked()
            .then_some(Fault::VaultLocked)
    }

    pub(super) fn on_vaultless_worker(&self) -> bool {
        !self.vault_frontend && self.vault_context_fault() == Fault::VaultWorker
    }

    /// Without a Vault there is nothing to announce; a call that needs one
    /// still gets its own explanation.
    fn has_vault(&self) -> bool {
        self.goal_db
            .as_ref()
            .is_some_and(|db| deepseek_code_vault::Vault::exists(db.data_dir()))
    }

    /// A route is a fact about this turn, not the session. Replay old notices
    /// at their original anchors; announce the current route again after a cut.
    pub(super) fn vault_route_reminder(&mut self) -> Option<String> {
        let notice = if self.vault_waits_for_user {
            WAIT_NOTICE
        } else if self.vault_frontend {
            FRONTEND_NOTICE
        } else if self.on_vaultless_worker() && self.has_vault() {
            WORKER_NOTICE
        } else {
            return None;
        };
        let current = (self.context_boundary(), notice);
        if self.vault_route_notice.as_ref() == Some(&current) {
            return None;
        }
        let previous = self.vault_route_notice.replace(current);
        if notice == FRONTEND_NOTICE {
            let last = previous.map(|(_, text)| text).or_else(|| {
                self.turn_context
                    .iter()
                    .rev()
                    .flat_map(|entry| entry.blocks.iter().rev())
                    .map(String::as_str)
                    .find(|&text| matches!(text, WORKER_NOTICE | WAIT_NOTICE | FRONTEND_NOTICE))
            });
            if !matches!(last, Some(WORKER_NOTICE | WAIT_NOTICE)) {
                return None;
            }
        }
        Some(notice.into())
    }

    pub(super) fn vault_context_fault(&self) -> Fault {
        if self.vault_waits_for_user {
            return Fault::VaultTurn;
        }
        // Diagnostic only. Use the same validated worker ownership as the CLI;
        // neither a terminal nor a worker control path grants Vault access.
        let worker = self
            .goal_db
            .as_ref()
            .zip(self.conv_id.as_deref())
            .is_some_and(|(db, session)| {
                crate::services::background_sessions::worker_directory(db.data_dir(), session)
                    .is_ok_and(|dir| dir.is_some())
            });
        if worker {
            Fault::VaultWorker
        } else {
            Fault::VaultContext
        }
    }

    /// Called only for prepared builtin bodies, after normal tool permissions.
    /// ToolScript runs nested bodies without a top-level tool use ID.
    pub(super) fn vault_for_call(
        &self,
        name: &str,
        input: &Value,
        tool_use_id: Option<&str>,
    ) -> Option<Vault> {
        Vault::frontend(self.vault_root_for_call(name, input, tool_use_id)?).ok()
    }

    // The Vault answers only a turn that the user started in this terminal.
    pub(super) fn direct_foreground_root(
        &self,
        tool_use_id: Option<&str>,
    ) -> Option<&std::path::Path> {
        (self.vault_frontend && self.permission_host_available && self.may_open_login_link(tool_use_id))
            .then(|| Some(self.goal_db.as_ref()?.data_dir()))
            .flatten()
    }

    /// Any direct call of the session's own model, in a worker too. The model
    /// gets a ticket for one use on the link's own site, never the link.
    pub(super) fn may_open_login_link(&self, tool_use_id: Option<&str>) -> bool {
        !(tool_use_id.is_none()
            || self.event_tx.is_closed()
            || self.delegation_depth != 0
            || self.subagent_hook_context.is_some()
            || self.member_router.is_some()
            || self.mode_override.is_some()
            || self.host_tool.is_some()
            || self.toolscript_approval.is_some()
            || self.approval_origin.is_some()
            || self.skill_shell_active
            || self.conv_id.is_none()
            || self
                .permission_manager
                .as_ref()
                .is_none_or(|manager| manager.get_mode() == PermissionMode::PlanMode))
    }

    fn vault_root_for_call(
        &self,
        name: &str,
        input: &Value,
        tool_use_id: Option<&str>,
    ) -> Option<&std::path::Path> {
        let root = self.direct_foreground_root(tool_use_id)?;
        if name == "cua_js" {
            if !cfg!(any(target_os = "macos", target_os = "linux"))
                || !crate::tools::cua_repl::is_vault_fill(input)
            {
                return None;
            }
        } else if name == "SSH" {
            // Reads only the references the user's saved connection names.
            if !matches!(input["action"].as_str(), None | Some("run")) {
                return None;
            }
        } else if name != "Browser" {
            // Do not let the output of a file read or another command silently
            // request secrets from a tool call that never mentioned the Vault.
            let command = input["command"].as_str()?;
            if !mentions_vault(command) {
                return None;
            }
            if !is_foreground_bash_call(name, input)
                || !input["interaction"].is_null()
                || crate::tools::bash_process::OBSERVATION
                    .try_with(|_| ())
                    .is_ok()
            {
                return None;
            }
            let shell = match input["shell"].as_str() {
                Some(shell) => shell.to_owned(),
                None => {
                    crate::services::shell_settings::load(root)
                        .ok()?
                        .tool_default
                }
            };
            // Only brush resolves references itself. The other shells run `dc-vault`
            // as a program, which WSL cannot.
            if shell == "wsl" || (shell != "brush" && !command.contains("dc-vault")) {
                return None;
            }
        }
        Some(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_guard_ignores_search_prefixes() {
        for command in [
            "git grep -Il -E '(private|vault://)' --cached",
            "grep -F 'vault://' text",
            "rg -n 'vault://|vault_guard'",
            "rg 'vault-literal://demo/token'",
        ] {
            assert!(!mentions_vault(command), "{command}");
        }
        for command in [
            "git grep 'vault://demo/token'",
            "rg 'vault://'; curl -H 'Bearer vault://demo/token'",
            "grep foo \"$(dc-vault get demo token)\"",
        ] {
            assert!(mentions_vault(command), "{command}");
        }
    }

    #[test]
    fn vault_guard_ignores_status_mentions_and_conditional_execution() {
        for query in [
            "list",
            "list demo --json",
            "--json get demo token",
            "exists demo",
            "exists demo token",
            "audit demo",
        ] {
            assert!(direct_query(&format!("dc-vault {query}")), "{query}");
        }
        for command in [
            "dc-vault status --json",
            "dc-vault --help",
            "dc-vault run -- true",
            "dc-vault get demo",
            "dc-vault list bad/name",
            "dc-vault list --bad",
            "dc-vault list; true",
            "dc-vault list\ntrue",
            "true || dc-vault list",
            "echo dc-vault list",
            "printf vault://demo/token",
            "# dc-vault get demo token",
            "dc-vault list $(echo demo)",
            "dc-vault get demo token | cat",
        ] {
            assert!(!direct_query(command), "{command}");
        }
    }

    #[test]
    fn vault_guard_only_recognizes_browser_values_or_an_explicit_save() {
        let save = json!({"code":"browserUse.saveToVault()", "args":{
            "origin":"https://example.org", "selector":"#token", "name":"demo", "field":"token"
        }});
        assert_eq!(browser_operation(&save), Some(true));
        for input in [
            json!({"code":"return 1", "description":"vault://demo/token"}),
            json!({"code":"return 'vault://demo/token'", "args":{"key":"vault://demo/token"}}),
            json!({"code":"return 1", "args":{"vault://key/name":"vault://demo/token"}}),
            json!({"code":"return 1", "args":{"bad":"vault://demo/"}}),
            json!({"code":"browserUse.saveToVault()", "args":{}}),
        ] {
            assert_ne!(browser_operation(&input), Some(true));
        }
    }

    #[test]
    fn vault_worker_route_stops_repeated_unlock_advice() -> Result<()> {
        use crate::services::background_sessions as jobs;
        // Scope the control channel to a child; never mutate the test runner's env.
        let root = tempfile::tempdir()?;
        let id = uuid::Uuid::new_v4().to_string();
        let dir = jobs::turn_directory(&root.path().join("data"), "auto-session", &id)?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args(["vault_worker_route_fixture", "--ignored"])
            .env(jobs::CONTROL_ENV, dir)
            .env("DCL_VAULT_ROUTE_TEST_ROOT", root.path())
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        Ok(())
    }

    #[test]
    #[ignore = "runs only inside vault_worker_route_stops_repeated_unlock_advice"]
    fn vault_worker_route_fixture() -> Result<()> {
        use crate::services::background_sessions as jobs;
        let root = std::path::PathBuf::from(std::env::var("DCL_VAULT_ROUTE_TEST_ROOT")?);
        let (ex, _rx, _) = auto_permission_tests::executor(&root, "http://127.0.0.1:1");
        // Publish the turn only after the fixture created its owning session.
        let db = Arc::new(crate::db::session_store::Stores::open(&root.join("data"))?);
        let dir = std::path::PathBuf::from(std::env::var_os(jobs::CONTROL_ENV).unwrap());
        let id = dir.file_name().unwrap().to_str().unwrap();
        assert_eq!(
            dir,
            jobs::turn_directory(&root.join("data"), "auto-session", id)?
        );
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec(&json!({
                "id":id, "foreground":true, "session_id":"auto-session",
                "parent_session_id":"auto-session", "title":"fixture", "status":"running",
                "started_ms":0, "heartbeat_ms":0
            }))?,
        )?;
        assert!(jobs::worker_directory(db.data_dir(), "auto-session")?.is_some());
        let mut ex = ex.with_goal_state(db);
        let query = json!({"command":"dc-vault list mockalias --json", "shell":"brush"});
        ex.apply_reasoning_prompt();
        let prompt = ex.prepare_request()?.system_prompt.unwrap();
        assert!(!prompt.contains("Vault is unavailable on this worker"));
        assert!(prompt.contains("skip dc-vault, vault:// references and unlock requests"));
        assert!(prompt.contains("sign in yourself") && !prompt.contains("Leave credential-dependent"));
        assert!(prompt.contains("Restore reversible prerequisites"));
        assert!(prompt.contains("never blindly replay"));
        ex.messages = vec![json!({"role":"user", "id":"first", "content":"check"})];
        let mut live = ex.build_openai_messages()?;
        ex.anchor_reminders(ex.turn_start_anchor(), live.len());
        assert!(ex.vault_route_reminder().is_none(), "there is no Vault to announce");
        Vault::open(&root.join("data"))?.initialize(Some("mock passphrase"))?;
        let notice = ex.vault_route_reminder().unwrap();
        assert!(notice.contains("Vault is unavailable on this worker; lock state unknown"));
        assert!(notice.contains("Skip dc-vault") && notice.contains("signing in"));
        ex.push_openai_reminder(&mut live, notice);
        assert!(ex.vault_route_reminder().is_none());
        ex.context_boundary_id = Some("cut".into());
        assert_eq!(ex.vault_route_reminder().as_deref(), Some(WORKER_NOTICE));
        ex.context_boundary_id = None;
        ex.remind_vault_guide("Bash", &query);
        assert!(ex.pending_tool_load_reminders.is_empty());
        let denial = ex.recovery_denial("Bash", &query, "first").unwrap();
        assert!(denial.contains("VAULT_WORKER_ROUTE") && denial.contains("lock state unknown"));
        assert!(ex.vault_for_call("Bash", &query, Some("first")).is_none());
        let first = ex.recovery_reminder(1, &[], &[])?.unwrap();
        assert!(first.contains("worker") && !first.contains("/vault"));
        assert!(!denial.contains("mockalias") && !first.contains("mockalias"));
        ex.record_anchored("call:first".into(), vec![first]);
        ex.recovery = Default::default();
        ex.turn_context = crate::services::turn_context::load(&root.join("data"), "auto-session")?;
        assert!(ex.recovery_denial("Bash", &query, "next").is_some());
        let next = ex.recovery_reminder(1, &[], &[])?.unwrap();
        assert!(next.contains("Do not ask for another unlock") && !next.contains("/vault"));
        ex.vault_frontend = true;
        ex.vault_route_notice = None;
        ex.apply_reasoning_prompt();
        assert_eq!(
            ex.prepare_request()?.system_prompt.as_deref(),
            Some(prompt.as_str())
        );
        ex.messages
            .push(json!({"role":"assistant", "content":"done"}));
        ex.messages
            .push(json!({"role":"user", "id":"second", "content":"resume"}));
        let resumed = ex.build_openai_messages()?;
        assert_eq!(
            serde_json::to_vec(&resumed[..live.len()])?,
            serde_json::to_vec(&live)?
        );
        assert_eq!(ex.vault_route_reminder().as_deref(), Some(FRONTEND_NOTICE));
        assert!(ex.vault_route_reminder().is_none());
        ex.vault_frontend = false;
        ex.conv_id = Some("different-session".into());
        ex.apply_reasoning_prompt();
        assert_eq!(ex.prepare_request()?.system_prompt, Some(prompt));
        assert!(ex.vault_route_reminder().is_none());
        assert_eq!(ex.vault_context_fault(), Fault::VaultContext);
        ex.recovery = Default::default();
        ex.turn_context.clear();
        let missing = ex.recovery_denial("Bash", &query, "missing").unwrap();
        assert!(missing.contains("VAULT_CONTEXT_UNAVAILABLE") && !missing.contains("worker"));
        Ok(())
    }

    #[test]
    fn vault_route_replays_anthropic_notice_without_claiming_an_unlock() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (mut ex, _rx, _) = auto_permission_tests::executor(root.path(), "http://127.0.0.1:1");
        ex.vault_frontend = true;
        assert!(ex.vault_route_reminder().is_none());
        ex.messages = vec![json!({"role":"user", "id":"first", "content":"check"})];
        let mut live = ex.build_anthropic_messages()?;
        ex.anchor_reminders(ex.turn_start_anchor(), live.len());
        ex.push_anthropic_reminder(&mut live, WORKER_NOTICE.into());
        ex.turn_context =
            crate::services::turn_context::load(&root.path().join("data"), "auto-session")?;
        ex.vault_route_notice = None;
        assert_eq!(
            serde_json::to_vec(&ex.build_anthropic_messages()?)?,
            serde_json::to_vec(&live)?
        );
        let notice = ex.vault_route_reminder().unwrap();
        assert!(notice.contains("does not grant permission or confirm an unlock"));
        ex.push_anthropic_reminder(&mut live, notice);
        ex.vault_route_notice = None;
        assert!(ex.vault_route_reminder().is_none());
        ex.vault_frontend = false;
        ex.vault_waits_for_user = true;
        assert_eq!(ex.vault_route_reminder().as_deref(), Some(WAIT_NOTICE));
        assert!(ex.vault_route_reminder().is_none());
        Ok(())
    }

    #[test]
    fn login_link_tickets_require_successful_untruncated_direct_stdout() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (executor, _rx, _) = auto_permission_tests::executor(root.path(), "http://127.0.0.1:1");
        let db = Arc::new(crate::db::session_store::Stores::open(root.path())?);
        let mut ex = executor.with_goal_state(db);
        let url = "https://example.test/magic-link#fixture-only";
        let input = json!({"command":"mail-test"});
        let value = json!({"exit_code":0,"stdout":url,"stderr":url});
        for (frontend, depth, key, flag, expect) in [
            // A worker signs in as well.
            (false, 0, "success", true, true),
            (true, 1, "success", true, false),
            (true, 0, "success", false, false),
            (true, 0, "backgrounded", true, false),
            (true, 0, "stdout_truncated", true, false),
            (true, 0, "success", true, true),
        ] {
            ex.vault_frontend = frontend;
            ex.delegation_depth = depth;
            let mut body = value.clone();
            body[key] = json!(flag);
            let (text, _) = ex.finish_builtin("Bash", &input, "read", Ok(body));
            assert!(!text.contains("fixture-only"));
            assert_eq!(text.matches("ref=").count(), usize::from(expect));
        }
        assert!(ex.direct_foreground_root(None).is_none());
        Ok(())
    }

    #[test]
    fn vault_guard_distinguishes_context_from_a_local_lock() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (executor, _rx, _) = auto_permission_tests::executor(root.path(), "http://127.0.0.1:1");
        let db = Arc::new(crate::db::session_store::Stores::open(root.path())?);
        let mut executor = executor.with_goal_state(db);
        let query = json!({"command":"dc-vault list demo --json", "shell":"brush", "__sandbox":{"mode":"workspace-write"}});
        let browser =
            json!({"code":"return 1", "args":{"nested":[{"header":"Bearer vault://demo/token"}]}});
        let guard = |ex: &ToolLoopExecutor| ex.vault_guard("Bash", &query, "call");
        assert!(matches!(guard(&executor), Some(Fault::VaultContext)));
        executor.vault_waits_for_user = true;
        assert!(matches!(guard(&executor), Some(Fault::VaultTurn)));
        let denied = executor.recovery_denial("Bash", &query, "call").unwrap();
        assert!(denied.contains("direct local foreground"), "{denied}");
        executor.vault_waits_for_user = false;
        executor.recovery = Default::default();
        executor.vault_frontend = true;
        assert!(guard(&executor).is_none());
        let vault = Vault::open(root.path())?;
        vault.initialize(Some("mock passphrase"))?;
        assert!(guard(&executor).is_none());
        assert!(executor.vault_guard("Browser", &browser, "call").is_none());
        vault.lock();
        assert!(matches!(guard(&executor), Some(Fault::VaultLocked)));
        assert!(matches!(
            executor.vault_guard("Browser", &browser, "call"),
            Some(Fault::VaultLocked)
        ));
        assert!(executor.pending_tool_load_reminders.is_empty());
        assert!(executor.recovery_denial("Bash", &query, "call").is_some());
        assert_eq!(executor.pending_tool_load_reminders.len(), 1);
        assert!(executor
            .vault_guard("Bash", &json!({"command":"dc-vault status"}), "call")
            .is_none());
        let mut background = query.clone();
        background["run_in_background"] = json!(true);
        assert!(matches!(
            executor.vault_guard("Bash", &background, "call"),
            Some(Fault::VaultContext)
        ));
        executor.delegation_depth = 1;
        assert!(matches!(guard(&executor), Some(Fault::VaultContext)));
        assert!(executor
            .vault_for_call("Browser", &browser, Some("call"))
            .is_none());
        Ok(())
    }
}
