use super::*;
use crate::permissions::PermissionMode;
use deepseek_code_vault::Vault;

impl ToolLoopExecutor {
    /// Called only for prepared builtin bodies, after normal tool permissions.
    /// ToolScript runs nested bodies without a top-level tool use ID.
    pub(super) fn vault_for_call(
        &self,
        name: &str,
        input: &Value,
        tool_use_id: Option<&str>,
    ) -> Option<Vault> {
        tool_use_id?;
        if !self.vault_frontend
            || !self.permission_host_available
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
            || self.permission_manager.as_ref()?.get_mode() == PermissionMode::PlanMode
        {
            return None;
        }
        let root = self.goal_db.as_ref()?.data_dir();
        if name == "cua_js" {
            if !cfg!(target_os = "macos") || !crate::tools::cua_repl::is_vault_fill(input) {
                return None;
            }
        } else if name != "Browser" {
            // Do not let the output of a file read or another command silently
            // request secrets from a tool call that never mentioned the Vault.
            let command = input["command"].as_str()?;
            if !command.contains("dc-vault") && !command.contains("vault://") {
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
            let brush = match input["shell"].as_str() {
                Some(shell) => shell == "brush",
                None => crate::services::shell_settings::load(root)
                    .is_ok_and(|settings| settings.tool_default == "brush"),
            };
            if !brush {
                return None;
            }
        }
        Vault::frontend(root).ok()
    }
}
