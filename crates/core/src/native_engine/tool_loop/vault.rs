use super::*;
use crate::native_engine::permission_response::{self, Pending, PermissionResponse};
use crate::permissions::PermissionMode;
use anyhow::{bail, ensure};
use deepseek_code_vault::{Action, Vault};

impl ToolLoopExecutor {
    pub(super) fn vault_available(&self) -> bool {
        self.vault_frontend
            && self.permission_host_available
            && !self.event_tx.is_closed()
            && self.delegation_depth == 0
            && self.subagent_hook_context.is_none()
            && self.member_router.is_none()
            && self.mode_override.is_none()
            && self.host_tool.is_none()
            && self.toolscript_approval.is_none()
            && self.approval_origin.is_none()
            && self.conv_id.is_some()
    }

    pub(super) async fn run_vault(
        &self,
        name: &str,
        input: &Value,
        id: &str,
        hook_asks: bool,
    ) -> Result<Value> {
        ensure!(
            self.vault_available(),
            "Vault requires an authorized local main session"
        );
        let manager = self
            .permission_manager
            .as_ref()
            .context("Missing Vault permission policy")?;
        let policy = manager.policy_snapshot();
        // Never consume a generic approved_call, including PreToolUse allow.
        let ask = match self.evaluate_tool_input(manager, name, input).result {
            PermissionResult::Denied(reason) => bail!("Permission denied: {reason}"),
            PermissionResult::RequiresConfirmation(_) => true,
            PermissionResult::Granted => hook_asks,
        };
        let schema = crate::tools::vault::definitions()
            .into_iter()
            .find(|tool| tool.name == name)
            .context("Unknown Vault tool")?
            .input_schema;
        crate::structured_output::validate_result(&schema, &input.to_string())
            .map_err(|_| anyhow!("Invalid {name} arguments"))?;
        let data_dir = self
            .goal_db
            .as_ref()
            .context("Missing session database")?
            .data_dir();
        let vault = Vault::open(data_dir)?;
        let permit = if name == "VaultList" {
            None
        } else {
            let field = |key: &str| input[key].as_str().context("Missing Vault argument");
            let action = if name == "VaultRequest" {
                Action::Request {
                    method: field("method")?.into(),
                    url: field("url")?.into(),
                    body: input.get("body").cloned(),
                }
            } else {
                Action::Exec {
                    operation: field("operation")?.into(),
                    project: input["project"].as_str().map(str::to_owned),
                }
            };
            Some(vault.prepare(field("credential")?, action)?)
        };
        let ask = ask || permit.as_ref().is_some_and(|p| p.needs_approval());
        let review: Result<()> = async {
            if ask {
                ensure!(
                    manager.get_mode() != PermissionMode::DontAsk,
                    "Vault approval unavailable in dontAsk mode"
                );
                let mut review = input.clone();
                if let Some(permit) = &permit {
                    review["target"] = json!(permit.target());
                }
                self.ask_vault_once(name, id, review).await?;
            }
            self.ensure_permission_continuation()?;
            ensure!(
                manager.policy_snapshot() == policy,
                "Permission policy changed during Vault review"
            );
            if let Some(reason) = self
                .loading_violation(name)
                .or_else(|| self.permission_hard_denial(name, input))
            {
                bail!("Permission denied: {reason}");
            }
            Ok(())
        }
        .await;
        if let Err(error) = review {
            if let Some(permit) = permit {
                permit.deny()?;
            }
            return Err(error);
        }
        match permit {
            Some(permit) => permit.execute(ask).await,
            None => Ok(serde_json::to_value(vault.list()?)?),
        }
    }

    // Only the foreground event recipient gets this request. Do not publish it
    // to remote question owners or race it against hooks or a mode change.
    async fn ask_vault_once(&self, name: &str, id: &str, input: Value) -> Result<()> {
        let request_id = uuid::Uuid::new_v4().to_string();
        let reply = permission_response::register(&self.permission_mailbox, &request_id).await;
        let _pending = Pending {
            mailbox: self.permission_mailbox.clone(),
            request_id: request_id.clone(),
        };
        self.event_tx
            .send(EngineEvent::ToolPermission {
                request_id,
                tool_use_id: id.into(),
                tool_name: name.into(),
                input,
            })
            .await
            .map_err(|_| anyhow!("Vault approval host disconnected"))?;
        let answer = tokio::select! {
            response = timeout(Duration::from_secs(300), reply) => response.context("Vault approval timed out")??,
            _ = self.event_tx.closed() => bail!("Vault approval host disconnected"),
        };
        match answer {
            PermissionResponse::Text(choice) if choice == "yes" => Ok(()),
            PermissionResponse::Allow {
                updated_input: None,
                commit: None,
                ..
            } => Ok(()),
            PermissionResponse::Deny {
                interrupt: true, ..
            } => {
                *self
                    .permission_interrupted
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some("Vault operation denied".into());
                bail!("Vault operation denied")
            }
            _ => bail!("Vault requires one-time approval of the original request"),
        }
    }
}
