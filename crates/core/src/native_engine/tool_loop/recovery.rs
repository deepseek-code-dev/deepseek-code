//! Per-turn tool recovery. Only the executor and typed adapter errors can set
//! these flags; neither tool payloads nor hook-added text are instructions.
use super::{recommendation::Route, *};
use crate::tools::browser::{classify_failure, BrowserFailure};
use std::collections::{hash_map::RandomState, BTreeSet};
use std::hash::BuildHasher;

/// Declaration order is delivery priority. Payloads stay in their own tool result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Fault {
    SharedService,
    VaultLocked,
    VaultContext,
    OutcomeUnknown,
    BrowserBusy,
    Repeated,
    Ssh,
}

impl Fault {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::SharedService => "PROTECTED_BROWSER_SERVICE",
            Self::VaultLocked => "VAULT_LOCKED",
            Self::VaultContext => "VAULT_CONTEXT_UNAVAILABLE",
            Self::OutcomeUnknown => "OUTCOME_UNKNOWN",
            Self::BrowserBusy => "BROWSER_BUSY",
            Self::Repeated => "REPEATED_FAILURE",
            Self::Ssh => "SSH_ALTERNATIVE",
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::SharedService => "Shared Browser service management is protected.",
            Self::VaultLocked => "The local Vault is locked.",
            Self::VaultContext => "No Vault access in this call; lock state unknown.",
            Self::OutcomeUnknown => "Prior Browser outcome unknown; inspect the bound page first.",
            Self::BrowserBusy => "A Browser controller is busy.",
            Self::Repeated => "Retry limit reached or another retry is already pending.",
            Self::Ssh => "Shell command using ssh failed.",
        }
    }

    fn guidance(self) -> &'static str {
        match self {
            Self::SharedService => "Do not stop or restart the shared Browser service. Inspect your own task only; leave other controllers and profiles intact.",
            Self::VaultLocked => "Ask the user to unlock /vault locally before retrying. Stop Vault-dependent operations and wait for the user. Do not create a temporary Vault or run unrelated diagnostics. Never request plaintext credentials or switch shells to bypass the lock.",
            Self::VaultContext => "Use an authorized local foreground Brush call or Browser args. If already in the foreground, ask the user to check /vault locally and submit a new prompt after unlocking. Stop Vault-dependent operations and wait for the user. Do not create a temporary Vault or run unrelated diagnostics. Do not disable the sandbox, switch to a PTY, or ask for secrets.",
            Self::OutcomeUnknown => "The previous Browser action may have completed. Do not resubmit. Check the bound page with Browser({\"code\":\"return await page.evaluate(() => location.origin)\",\"ensure_page\":false}), then verify the business result without exposing secrets.",
            Self::BrowserBusy => "The Browser controller is busy. Check the existing task and wait for its owner; do not force a restart or replay a submission.",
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
    retries: HashMap<RetryKey, u8>,
    retry_reserved: BTreeSet<RetryKey>,
    inspect_browser: bool,
    ssh_checked: bool,
    blocked: bool,
    ran: bool,
    blocked_batches: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct RetryKey {
    local: bool,
    digest: u64,
}

impl Recovery {
    pub(super) fn has_feedback(&self) -> bool {
        !self.pending.is_empty()
    }

    fn key(&self, tool: &str, input: &Value, cwd: &str) -> Option<RetryKey> {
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
        let service_command = match name {
            "Bash" => input["command"]
                .as_str()
                .is_some_and(manages_shared_browser),
            "Browser" => input["code"].as_str().is_some_and(closes_shared_browser),
            _ => false,
        };
        if service_command {
            return Some(Fault::SharedService);
        }
        if name == "Browser" && self.inspect_browser {
            if browser_inspection(input) {
                return None;
            }
            return Some(Fault::OutcomeUnknown);
        }
        if self.retries.is_empty() {
            return None;
        }
        let key = self.key(name, input, cwd)?;
        let failed = self.retries.get(&key).copied()?;
        if failed >= 2 || !self.retry_reserved.insert(key) {
            return Some(Fault::Repeated);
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
        if result.is_ok() && crate::permissions::PermissionManager::is_file_edit_tool(name) {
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
            if result.is_ok() && browser_inspection(input) {
                self.inspect_browser = false;
                self.pending.remove(&Fault::OutcomeUnknown);
            }
            if let Some(failure) = result.as_ref().err().and_then(classify_failure) {
                let fault = match failure {
                    BrowserFailure::OutcomeUnknown => {
                        self.inspect_browser = true;
                        Fault::OutcomeUnknown
                    }
                    BrowserFailure::Busy => Fault::BrowserBusy,
                };
                self.pending.insert(fault);
                if fault == Fault::OutcomeUnknown {
                    return Some(fault);
                }
                classified = Some(fault);
            }
        }
        if result.is_ok() && self.retries.is_empty() {
            return None;
        }
        let key = self.key(name, input, cwd)?;
        self.retry_reserved.remove(&key);
        if result.is_ok() {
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
        *failed = failed.saturating_add(1);
        if *failed >= 2 {
            self.pending.insert(Fault::Repeated);
        }
        classified
    }
}

// Never request a full URL, DOM or screenshot as a recovery step: the previous
// action may have handled credentials. Arbitrary scripts are not inspections.
fn browser_inspection(input: &Value) -> bool {
    input["ensure_page"] == false
        && input["state"] != true
        && input.get("task_id").is_none()
        && input.get("args").is_none()
        && input["code"].as_str().is_some_and(|s| {
            s.trim().trim_end_matches(';') == "return await page.evaluate(() => location.origin)"
        })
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
            r#"(?:shutdown\s*\(|run\s*\(\s*['"]shutdown['"]|"#,
            r#"close\s*\(\s*\{[^}]*?\bcloseBrowser['"]?\s*:\s*true\b)"#,
        ))
        .unwrap()
    });
    SHUTDOWN.is_match(code)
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
                (args.contains(&"server")
                    && args
                        .iter()
                        .any(|s| matches!(*s, "stop" | "restart" | "wipe-profile")))
                    || (args.contains(&"close") && args.contains(&"--close-browser"))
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

impl ToolLoopExecutor {
    pub(super) fn recovery_cwd(&self, name: &str, input: &Value) -> String {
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
            self.recovery.guard(name, input, &cwd)
        })?;
        self.recovery.pending.insert(fault);
        self.recovery.blocked = true;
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
        let route = self.task_route(iteration, queued);
        let state = &mut self.recovery;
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
            let reason = pending.first().map(|f| f.guidance()).unwrap_or_default();
            anyhow::bail!("Stopped after three blocked tool batches without progress. {reason}");
        }
        let previous = std::mem::replace(&mut state.previous, pending.clone());
        let mut notices = Vec::new();
        for fault in &pending {
            if previous.contains(fault) {
                continue;
            }
            let text = if *fault == Fault::Ssh {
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
