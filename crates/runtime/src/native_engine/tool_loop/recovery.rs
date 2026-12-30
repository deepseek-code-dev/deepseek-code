//! Per-turn tool recovery. Only the executor and typed adapter errors can set
//! these flags; neither tool payloads nor hook-added text are instructions.
use super::{recommendation::Route, *};
use crate::tools::browser::{
    classify_failure, unknown_target, BrowserFailure, BrowserTarget, OriginCheck, ORIGIN_CHECK,
};
use std::collections::{hash_map::RandomState, BTreeSet};
use std::hash::BuildHasher;

/// Declaration order is delivery priority. Payloads stay in their own tool result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Fault {
    SharedService,
    VaultLocked,
    VaultNotConfigured,
    VaultContext,
    VaultWorker,
    VaultTurn,
    VaultSteer,
    OutcomeUnknown,
    OriginChecked,
    PageClosed,
    BrowserBusy,
    BrowserOwnedElsewhere,
    RepeatedEdit,
    Repeated,
    Ssh,
}

impl Fault {
    fn is_vault_context(self) -> bool {
        matches!(self, Self::VaultContext | Self::VaultWorker)
    }

    pub(super) fn code(self) -> &'static str {
        match self {
            Self::SharedService => "PROTECTED_BROWSER_SERVICE",
            Self::VaultLocked => "VAULT_LOCKED",
            Self::VaultNotConfigured => "VAULT_NOT_CONFIGURED",
            Self::VaultContext => "VAULT_CONTEXT_UNAVAILABLE",
            Self::VaultWorker => "VAULT_WORKER_ROUTE",
            Self::VaultTurn | Self::VaultSteer => "VAULT_NEEDS_USER_MESSAGE",
            Self::OutcomeUnknown | Self::OriginChecked | Self::PageClosed => "OUTCOME_UNKNOWN",
            Self::BrowserBusy => "BROWSER_BUSY",
            Self::BrowserOwnedElsewhere => "BROWSER_OWNED_ELSEWHERE",
            Self::Repeated | Self::RepeatedEdit => "REPEATED_FAILURE",
            Self::Ssh => "SSH_ALTERNATIVE",
        }
    }

    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::SharedService => "Other sessions use the shared Browser service, so it stays running.",
            Self::VaultLocked => "The local Vault is locked.",
            Self::VaultNotConfigured => "The local terminal reported no configured Vault.",
            Self::VaultContext => "This call lacks direct local foreground Vault authorization; lock state unknown. Queued input, mid-turn messages and automatic continuations after agent notifications do not grant it. Ask the user to type a new message directly in the idle local terminal.",
            Self::VaultWorker => "This turn runs in a worker without the terminal's Vault capability; lock state unknown.",
            Self::VaultTurn => "Vault requires a direct local foreground request. Queued turns, automatic follow-ups and retries after context overflow do not carry that authorization.",
            Self::VaultSteer => "New mid-turn input ended foreground Vault access for the rest of this turn. This does not mean the Vault is locked.",
            Self::OutcomeUnknown | Self::OriginChecked | Self::PageClosed => self.guidance(),
            Self::BrowserBusy => "Another Browser call is running.",
            Self::BrowserOwnedElsewhere => "Another process controls this Browser.",
            Self::RepeatedEdit => "Unchanged Edit retry blocked. Correct the arguments or use another available editing method.",
            Self::Repeated => "Retry limit reached or another retry is already pending.",
            Self::Ssh => "Shell command using ssh failed.",
        }
    }

    fn guidance(self) -> &'static str {
        match self {
            Self::SharedService => "Do not stop or restart a shared browser service (such as a dsb server another program runs) unless this session started it. The Browser tool needs no service: it starts its own Chrome, and Browser with profile: \"NAME\" picks a persistent profile. For a service this session started, run `dsb server stop` or `dsb server restart` without `--force`; dsb refuses while tasks are active, so close your own tasks first. If a service you did not start is stuck, start your own on another port (`dsb server start --port N`). Leave other controllers and profiles intact.",
            Self::VaultLocked => "Ask the user to unlock /vault locally, then send a new message to continue. Keep any login page open. Do not retry in this turn, request secrets or switch shells to bypass the lock.",
            Self::VaultNotConfigured => "No credentials were read. If needed, ask the user to configure /vault locally or sign in on the open page. Never ask for secrets in chat.",
            Self::VaultWorker => "This worker cannot use the Vault in this turn. Only the Vault is affected: signing in and other login steps the user asked for stay allowed. Do not retry, request an unlock, bypass permissions or ask for secrets. Continue independent work.",
            Self::VaultContext => "Stop Vault-dependent operations. Ask the user to type a new message directly in the idle local terminal. Do not request a /vault unlock, bypass permissions or ask for secrets. Continue independent work.",
            Self::VaultTurn => "Stop Vault-dependent work. Once the local terminal is idle, ask the user to submit the request directly as a new foreground turn, not while work is running. Do not request an unlock, bypass permissions or ask for secrets. Continue independent work.",
            Self::VaultSteer => "Skip dc-vault and vault:// references. Only if the Vault is needed, ask for a new direct request when the local terminal is idle. Do not request an unlock or ask for secrets. Continue independent work.",
            Self::OutcomeUnknown => "Bound-page origin check failed. Do not resubmit. Only Browser({\"code\":\"return await page.evaluate(() => location.origin)\",\"ensure_page\":false}) is allowed; omit task_id, state and args (args:{} is also safe). You may repeat this read-only check later on the same task. If still unavailable, report the unknown outcome.",
            Self::OriginChecked => "Bound-page origin checked. The business result is still unknown. Do not resubmit. In the next response verify the result read-only on the same task, without credentials, full URLs or page state.",
            Self::PageClosed => "The page or its browser has closed, so it cannot be checked, and what the last action did is still unknown. Do not resubmit it. In the next response call Browser again (it opens a new page) and verify the result read-only first.",
            Self::BrowserBusy => "Wait for the current Browser call to finish.",
            Self::BrowserOwnedElsewhere => "Use the owning terminal; do not retry here or force a restart.",
            Self::RepeatedEdit => "The same Edit failed twice with the same error. Do not repeat it unchanged. Check the exact file text and supply both old_string and new_string, or use edits with complete replacement pairs.",
            Self::Repeated => "The same operation failed twice. Inspect the cause or change the input instead of retrying unchanged.",
            Self::Ssh => "A shell command using ssh failed. Prefer the dedicated tool:",
        }
    }
}

#[derive(Default)]
pub(super) struct Recovery {
    pending: BTreeSet<Fault>,
    previous: BTreeSet<Fault>,
    // Ephemeral, keyed digests only. Arguments may include credentials.
    hash: RandomState,
    retries: HashMap<RetryKey, Failures>,
    retry_reserved: BTreeSet<RetryKey>,
    browser: BrowserGuard,
    uncertain_scripts: BTreeSet<u64>,
    ssh_checked: bool,
    blocked: bool,
    ran: bool,
    blocked_batches: u8,
}

#[derive(Default)]
enum BrowserGuard {
    #[default]
    Open,
    Locked(Option<BrowserTarget>),
    // Siblings were generated before the model could see the failure.
    UntilFeedback,
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.guidance())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct RetryKey {
    local: bool,
    digest: u64,
}

#[derive(Default)]
struct Failures {
    count: u8,
    edit_error: Option<u64>,
}

impl Recovery {
    pub(super) fn note_vault_steer(&mut self) {
        // A lock notice from the preceding tool batch is no longer actionable.
        self.pending.remove(&Fault::VaultLocked);
        self.pending.remove(&Fault::VaultNotConfigured);
        self.pending.insert(Fault::VaultSteer);
    }

    fn script_digest(&self, input: &Value) -> u64 {
        let code = input["code"].as_str().unwrap_or_default();
        self.hash
            .hash_one(code.trim().trim_end_matches(';').trim_end())
    }

    /// Part of the approved serial Browser body, never a new tool invocation.
    pub(super) async fn run_browser<T: Into<Value>>(
        &self,
        backend: &impl crate::tools::browser::CheckOrigin,
        root: &std::path::Path,
        session: &str,
        input: &Value,
        run: impl std::future::Future<Output = Result<T>>,
    ) -> Result<Value> {
        if let BrowserGuard::Locked(target) = &self.browser {
            if browser_inspection(input) {
                if let Some(target) = target {
                    match backend.check_origin(root, session, target, true).await {
                        OriginCheck::Checked => {
                            return Ok(Value::String(Fault::OriginChecked.guidance().into()))
                        }
                        OriginCheck::Closed => {
                            return Err(anyhow::anyhow!("[OUTCOME_UNKNOWN]").context(Fault::PageClosed))
                        }
                        OriginCheck::Failed(reason) => {
                            anyhow::bail!("[OUTCOME_UNKNOWN] {reason}. {}", Fault::OutcomeUnknown)
                        }
                    }
                }
            }
            anyhow::bail!("[OUTCOME_UNKNOWN] {}", Fault::OutcomeUnknown);
        }
        match run.await {
            Err(error) if classify_failure(&error) == Some(BrowserFailure::OutcomeUnknown) => {
                if let Some(target) = unknown_target(&error) {
                    if !browser_inspection(input) {
                        match backend.check_origin(root, session, target, false).await {
                            OriginCheck::Checked => return Err(error.context(Fault::OriginChecked)),
                            OriginCheck::Closed => return Err(error.context(Fault::PageClosed)),
                            OriginCheck::Failed(reason) => {
                                return Err(error.context(reason).context(Fault::OutcomeUnknown))
                            }
                        }
                    }
                }
                Err(error.context(Fault::OutcomeUnknown))
            }
            result => result.map(Into::into),
        }
    }

    /// The host looks at its own page, so only the check itself may pass while
    /// an outcome is unknown, and only for the browser that it concerns.
    pub(super) fn remote_browser_allowed(&self, input: &Value) -> Result<()> {
        let BrowserGuard::Locked(target) = &self.browser else {
            return Ok(());
        };
        let mut input = input.clone();
        if let Some(input) = input.as_object_mut() {
            input.remove(crate::tools::browser::TYPED_MESSAGE);
        }
        anyhow::ensure!(
            target.is_none() && browser_inspection(&input),
            "[OUTCOME_UNKNOWN] {}",
            Fault::OutcomeUnknown
        );
        Ok(())
    }

    pub(super) fn has_feedback(&self) -> bool {
        !self.pending.is_empty()
    }

    fn key(&self, tool: &str, input: &Value, cwd: &str) -> Option<RetryKey> {
        if tool == "Edit" {
            return Some(RetryKey {
                local: true,
                digest: self.hash.hash_one((tool, input, cwd)),
            });
        }
        if !matches!(
            tool,
            "Bash" | "Node" | "Python" | "SSH" | "cua_js" | "Browser"
        ) {
            return None;
        }
        let mut args = input.clone();
        if let Some(fields) = args.as_object_mut() {
            fields.remove("description");
        }
        Some(RetryKey {
            local: matches!(tool, "Bash" | "Node" | "Python"),
            digest: self.hash.hash_one((tool, args, cwd)),
        })
    }

    /// Serial preparation precedes parallel execution. Reserve the remaining
    /// retry now, so two siblings cannot both spend the last attempt.
    fn guard(&mut self, name: &str, input: &Value, cwd: &str) -> Option<Fault> {
        if name == "Browser" {
            match self.browser {
                BrowserGuard::Locked(_) if browser_inspection(input) => return None,
                BrowserGuard::Locked(_) => return Some(Fault::OutcomeUnknown),
                BrowserGuard::UntilFeedback => return Some(Fault::OriginChecked),
                BrowserGuard::Open => {}
            }
            if self.uncertain_scripts.contains(&self.script_digest(input)) {
                return Some(Fault::OriginChecked);
            }
        }
        if self.retries.is_empty() {
            return None;
        }
        let key = self.key(name, input, cwd)?;
        let failed = self.retries.get(&key)?;
        if failed.count >= 2 || !self.retry_reserved.insert(key) {
            return Some(if name == "Edit" {
                Fault::RepeatedEdit
            } else {
                Fault::Repeated
            });
        }
        None
    }

    pub(super) fn observe(
        &mut self,
        name: &str,
        input: &Value,
        cwd: &str,
        result: &Result<Value>,
    ) -> Option<Fault> {
        self.ran = true;
        // Edit returns Err for bad arguments but Ok({success:false}) for text mismatches.
        let edit_error = if name == "Edit" {
            match result {
                Err(error) => Some(self.hash.hash_one(error.to_string())),
                Ok(value) if value["success"] == false => Some(self.hash.hash_one(&value["error"])),
                _ => None,
            }
        } else {
            None
        };
        let succeeded = result.as_ref().is_ok_and(|value| value["success"] != false);
        if succeeded && crate::permissions::PermissionManager::is_file_edit_tool(name) {
            // The same build/test command now runs against different source.
            self.retries.retain(|key, _| !key.local);
            self.retry_reserved.retain(|key| !key.local);
        }
        if name == "SSH"
            && result.is_ok()
            && matches!(input["action"].as_str(), Some("list" | "run") | None)
        {
            self.ssh_checked = true;
            self.pending.remove(&Fault::Ssh);
        }
        let mut classified = None;
        if name == "Browser" {
            if matches!(self.browser, BrowserGuard::Locked(_)) && browser_inspection(input) {
                if result.is_ok() {
                    self.browser = BrowserGuard::UntilFeedback;
                    self.pending.remove(&Fault::OutcomeUnknown);
                    self.pending.insert(Fault::OriginChecked);
                } else if result.as_ref().is_err_and(page_closed) {
                    self.browser = BrowserGuard::UntilFeedback;
                    self.pending.remove(&Fault::OutcomeUnknown);
                    self.pending.insert(Fault::PageClosed);
                } else {
                    self.pending.insert(Fault::OutcomeUnknown);
                }
                return None;
            }
            if let Err(error) = result {
                match classify_failure(error) {
                    Some(BrowserFailure::OutcomeUnknown) => {
                        if !browser_inspection(input) {
                            self.uncertain_scripts.insert(self.script_digest(input));
                        }
                        let fault = if error.downcast_ref::<Fault>() == Some(&Fault::OriginChecked)
                        {
                            self.browser = BrowserGuard::UntilFeedback;
                            Fault::OriginChecked
                        } else if page_closed(error) {
                            self.browser = BrowserGuard::UntilFeedback;
                            Fault::PageClosed
                        } else {
                            self.browser = BrowserGuard::Locked(unknown_target(error).cloned());
                            Fault::OutcomeUnknown
                        };
                        self.pending.insert(fault);
                        return Some(fault);
                    }
                    // The tool error already gives the action. No extra system reminder.
                    Some(BrowserFailure::Busy) => classified = Some(Fault::BrowserBusy),
                    Some(BrowserFailure::OwnedElsewhere) => classified = Some(Fault::BrowserOwnedElsewhere),
                    None => {}
                }
            }
        }
        let recovered = result.is_ok() && edit_error.is_none();
        if recovered && self.retries.is_empty() {
            return None;
        }
        let key = self.key(name, input, cwd)?;
        self.retry_reserved.remove(&key);
        if recovered {
            self.retries.remove(&key);
            return None;
        }
        if name == "Bash"
            && result
                .as_ref()
                .is_err_and(|err| err.is::<crate::tools::vault::StatusWithoutAccess>())
        {
            // Leave the shell's structured result intact for the output renderer.
            self.pending.insert(Fault::VaultContext);
        }
        if name == "Bash"
            && !self.ssh_checked
            && input["command"].as_str().is_some_and(has_ssh_command)
        {
            self.pending.insert(Fault::Ssh);
        }
        let failed = self.retries.entry(key).or_default();
        if failed.edit_error != edit_error {
            failed.count = 0;
            failed.edit_error = edit_error;
        }
        failed.count = failed.count.saturating_add(1);
        if failed.count >= 2 {
            if name == "Edit" {
                self.pending.insert(Fault::RepeatedEdit);
                return Some(Fault::RepeatedEdit);
            }
            self.pending.insert(Fault::Repeated);
        }
        classified
    }
}

fn page_closed(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Fault>() == Some(&Fault::PageClosed)
}

// Never request a full URL, DOM or screenshot as a recovery step: the previous
// action may have handled credentials. Arbitrary scripts are not inspections.
fn browser_inspection(input: &Value) -> bool {
    input["ensure_page"] == false
        && input.get("state").is_none_or(|state| state == false)
        && input.get("task_id").is_none()
        && input
            .get("args")
            .is_none_or(|args| args.as_object().is_some_and(|args| args.is_empty()))
        && input["code"]
            .as_str()
            .is_some_and(|s| s.trim().trim_end_matches(';') == ORIGIN_CHECK)
}

// These checks prevent common accidental service-management commands. They are
// not a sandbox for arbitrary programs; the backend must enforce ownership too.
fn closes_shared_browser(code: &str) -> bool {
    if !code.contains("browserUse") {
        return false;
    }
    static SHUTDOWN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?m)(?:^|[;{}()=:,])\s*(?:return\s+)?(?:await\s+)?browserUse\s*\.\s*",
            r#"(?:shutdown\s*\(|run\s*\(\s*['"]shutdown['"])"#,
        ))
        .unwrap()
    });
    SHUTDOWN.is_match(code)
}

/// Whether `dsb` only prints its help: it does so for a help option anywhere
/// before `--`. The words of a command substitution are not its options.
fn dsb_shows_help<'a>(args: impl IntoIterator<Item = &'a str>) -> bool {
    args.into_iter()
        .take_while(|word| *word != "--" && !word.contains(['$', '`', '<']))
        .any(|word| matches!(word, "--help" | "-h"))
}

fn manages_shared_browser(command: &str) -> bool {
    if !command.contains("dsb")
        && !command.contains("deepseek-browser-use")
        && !command.contains("/playwright/command")
    {
        return false;
    }
    split_shell_segments(command).iter().any(|words| {
        let mut iter = words.iter().map(String::as_str).skip_while(|w| {
            matches!(
                *w,
                "env" | "sudo" | "-n" | "exec" | "command" | "then" | "do"
            ) || w.contains('=')
        });
        let Some(exe) = iter.next() else { return false };
        let args: Vec<_> = iter.collect();
        let targets_service = || {
            args.iter()
                .any(|s| matches!(*s, "dsb" | "dsb.service") || s.contains("deepseek-browser-use"))
        };
        match exe.rsplit(['/', '\\']).next().unwrap_or(exe) {
            "dsb" | "dsb.exe" => {
                // `close --close-browser` is safe: dsb refuses it while another task
                // uses that browser.
                args.contains(&"server")
                    && !dsb_shows_help(args.iter().copied())
                    && args
                        .iter()
                        .any(|s| matches!(*s, "stop" | "restart" | "wipe-profile"))
            }
            "systemctl" | "service" => {
                targets_service()
                    && args
                        .iter()
                        .any(|s| matches!(*s, "stop" | "restart" | "kill"))
            }
            "pkill" | "killall" => targets_service(),
            "curl" | "wget" => {
                args.iter().any(|s| s.contains("/playwright/command"))
                    && args.iter().any(|s| s.contains("shutdown"))
            }
            _ => false,
        }
    })
}

/// A Browser service this session launched. `dsb` prints the address and PID
/// only when it started the process itself, not when one was already running.
#[derive(serde::Serialize, serde::Deserialize)]
struct OwnedBrowser {
    port: u16,
    /// Started without `--port`, so commands without it reach this service.
    default: bool,
    pid: u32,
}

/// The `dsb server <action>` calls in a command, with their explicit port.
fn dsb_server_actions(command: &str) -> Vec<(String, Option<String>, Vec<String>)> {
    split_shell_segments(command)
        .into_iter()
        .filter_map(|words| {
            let dsb = words.iter().position(|word| {
                matches!(word.rsplit(['/', '\\']).next(), Some("dsb" | "dsb.exe"))
            })?;
            let args = words[dsb + 1..].to_vec();
            if dsb_shows_help(args.iter().map(String::as_str)) {
                return None;
            }
            let server = args.iter().position(|word| word == "server")?;
            let action = args[server + 1..]
                .iter()
                .find(|word| {
                    matches!(word.as_str(), "start" | "stop" | "restart" | "wipe-profile")
                })?
                .clone();
            let port = args.iter().enumerate().find_map(|(i, word)| {
                word.strip_prefix("--port=")
                    .map(str::to_owned)
                    .or_else(|| (word == "--port").then(|| args.get(i + 1).cloned())?)
            });
            Some((action, port, args))
        })
        .collect()
}

/// Whether every service command stops or restarts a service in `owned`.
/// `--force` would also end tasks of other sessions, which dsb cannot tell apart.
fn manages_only_owned(command: &str, owned: &[OwnedBrowser]) -> bool {
    // These select another service or profile than the recorded one.
    if command.contains("DSB_") || command.contains("--base-url") {
        return false;
    }
    let managed = split_shell_segments(command)
        .iter()
        .filter(|words| manages_shared_browser(&words.join(" ")))
        .count();
    let actions: Vec<_> = dsb_server_actions(command)
        .into_iter()
        .filter(|(action, ..)| action != "start")
        .collect();
    managed > 0
        && managed == actions.len()
        && actions.iter().all(|(action, port, args)| {
            matches!(action.as_str(), "stop" | "restart")
                && !args.iter().any(|word| word.starts_with("--force"))
                && owned.iter().any(|service| match port {
                    Some(port) => port.parse() == Ok(service.port),
                    None => service.default,
                })
        })
}

/// Services a successful command reports as launched by itself.
fn launched_browsers(command: &str, output: &str) -> Vec<OwnedBrowser> {
    static READY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"服务已就绪[:：]https?://[^\s:/]+:(\d+)\(pid (\d+)").unwrap()
    });
    let actions = dsb_server_actions(command);
    if !actions
        .iter()
        .any(|(action, ..)| matches!(action.as_str(), "start" | "restart"))
    {
        return Vec::new();
    }
    READY
        .captures_iter(output)
        .filter_map(|found| {
            let port = found[1].parse().ok()?;
            Some(OwnedBrowser {
                port,
                default: !actions
                    .iter()
                    .any(|(_, explicit, _)| explicit.as_deref() == Some(&found[1])),
                pid: found[2].parse().ok()?,
            })
        })
        .collect()
}

impl ToolLoopExecutor {
    /// Kept outside the turn: the engine process may be replaced between turns.
    fn owned_browsers_path(&self) -> Option<std::path::PathBuf> {
        let root = self
            .search_config_path
            .as_deref()
            .and_then(crate::data_layout::data_root_of)?;
        let session = self.conv_id.as_deref()?;
        Some(
            root.join("state/browser-services")
                .join(format!("{session}.json")),
        )
    }

    fn owned_browsers(&self) -> Vec<OwnedBrowser> {
        let mut owned: Vec<OwnedBrowser> = self
            .owned_browsers_path()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        owned.retain(|service| !crate::services::session_worker::process_exited(service.pid));
        owned
    }

    fn manages_foreign_browser(&self, name: &str, input: &Value) -> bool {
        match name {
            "Bash" => input["command"].as_str().is_some_and(|command| {
                manages_shared_browser(command)
                    && !manages_only_owned(command, &self.owned_browsers())
            }),
            "Browser" => input["code"].as_str().is_some_and(closes_shared_browser),
            _ => false,
        }
    }

    pub(super) fn record_launched_browser(
        &self,
        name: &str,
        input: &Value,
        result: &Result<Value>,
    ) {
        let (Some(command), Ok(result)) = (input["command"].as_str(), result) else {
            return;
        };
        if name != "Bash" || !command.contains("dsb") {
            return;
        }
        let output = format!(
            "{}\n{}",
            result["stdout"].as_str().unwrap_or_default(),
            result["stderr"].as_str().unwrap_or_default()
        );
        let launched = launched_browsers(command, &output);
        let Some(path) = self.owned_browsers_path().filter(|_| !launched.is_empty()) else {
            return;
        };
        let mut owned = self.owned_browsers();
        owned.retain(|old| launched.iter().all(|new| new.port != old.port));
        owned.extend(launched);
        let saved = std::fs::create_dir_all(path.parent().unwrap())
            .map_err(anyhow::Error::from)
            .and_then(|()| Ok(std::fs::write(&path, serde_json::to_vec(&owned)?)?));
        if let Err(error) = saved {
            tracing::warn!(%error, "Recording the Browser service this session started");
        }
    }

    pub(super) fn recovery_cwd(&self, name: &str, input: &Value) -> String {
        if name == "Bash" && !input["cwd"].is_null() {
            return crate::tools::bash_call_directory(input, self.get_workspace_cwd())
                .ok()
                .flatten()
                .unwrap_or_else(|| self.get_workspace_cwd().to_owned());
        }
        if is_foreground_bash_call(name, input) {
            self.shell_result_cwd()
        } else {
            self.get_workspace_cwd().to_owned()
        }
    }

    /// Called after approval, on the actual arguments, including nested calls.
    pub(super) fn recovery_denial(
        &mut self,
        name: &str,
        input: &Value,
        id: &str,
    ) -> Option<String> {
        let fault = self.vault_guard(name, input, id).or_else(|| {
            let cwd = self.recovery_cwd(name, input);
            let full_access = crate::permissions::full_access()
                && self.permission_manager.as_ref().is_some_and(|manager| {
                    manager.get_mode() == crate::permissions::PermissionMode::BypassPermissions
                });
            if !full_access && self.manages_foreign_browser(name, input) {
                return Some(Fault::SharedService);
            }
            self.recovery.guard(name, input, &cwd)
        })?;
        self.recovery.pending.insert(fault);
        self.recovery.blocked = true;
        if fault == Fault::VaultLocked {
            // The call never ran, but the next one after unlocking needs the guide.
            self.remind_vault_guide(name, input);
        }
        Some(format!(
            "Error: [{}] Tool not executed. {}",
            fault.code(),
            fault.reason()
        ))
    }

    /// One host block, after the complete result batch (including images).
    /// Never interpolate a tool's error string, script, or untrusted result.
    pub(super) fn recovery_reminder(
        &mut self,
        iteration: usize,
        queued: &[crate::services::input_queue::DeliveredInput],
        tools: &[crate::tools::ToolDefinition],
    ) -> Result<Option<String>> {
        if self.recovery.pending.remove(&Fault::VaultContext) {
            self.recovery.pending.insert(self.vault_context_fault());
        }
        // Only trust host reminders, never user messages or shell output. A fresh
        // user turn resets Recovery but can still be routed to the same worker.
        let context_seen = self.recovery.pending.iter().any(|f| f.is_vault_context())
            && self.turn_context.iter().any(|entry| {
                entry.blocks.iter().any(|block| {
                    block.lines().any(|line| {
                        line == Fault::VaultContext.guidance()
                            || line == Fault::VaultWorker.guidance()
                    })
                })
            });
        let advice = |fault: &Fault| {
            if context_seen && fault.is_vault_context() {
                "Vault access is still unavailable. Report the route or missing capability and stop Vault-dependent work. Do not ask for another unlock, retry, bypass permissions or request secrets."
            } else {
                fault.guidance()
            }
        };
        let route = self.task_route(iteration, queued);
        let state = &mut self.recovery;
        if matches!(state.browser, BrowserGuard::UntilFeedback) {
            state.browser = BrowserGuard::Open;
        }
        state.retry_reserved.clear();
        let new_task = queued
            .iter()
            .any(|m| m.prompt_origin.as_deref() == Some("typed"));
        if new_task {
            state.retries.clear();
            state.ssh_checked = false;
            state.previous.clear();
        }
        if state.blocked && !state.ran && !new_task {
            state.blocked_batches += 1;
        } else {
            state.blocked_batches = 0;
        }
        state.blocked = false;
        state.ran = false;
        let pending = std::mem::take(&mut state.pending);
        if state.blocked_batches >= 3 {
            let reason = pending.first().map(advice).unwrap_or_default();
            anyhow::bail!("Stopped after three blocked tool batches without progress. {reason}");
        }
        let previous = std::mem::replace(&mut state.previous, pending.clone());
        let mut notices = Vec::new();
        for fault in &pending {
            if previous.contains(fault) {
                continue;
            }
            let text = if fault.is_vault_context()
                || matches!(fault, Fault::VaultTurn | Fault::VaultSteer)
            {
                format!("{}\n{}", fault.reason(), advice(fault))
            } else if *fault == Fault::Ssh {
                let Some(hint) = self.route_hint(Route::Ssh, tools) else {
                    continue;
                };
                format!("{} {hint}", fault.guidance())
            } else {
                fault.guidance().to_owned()
            };
            notices.push(text);
            if notices.len() == 2 {
                break;
            }
        }
        if let Some(route) = route.filter(|_| notices.is_empty() && pending.is_empty()) {
            if let Some(hint) = self.route_hint(route, tools) {
                notices.push(format!("Task-specific tool: {hint}"));
            }
        }
        Ok((!notices.is_empty()).then(|| {
            format!(
                "<system-reminder>\n{}\n</system-reminder>",
                notices.join("\n")
            )
        }))
    }
}

#[cfg(test)]
mod tests;
