//! Channel-agnostic slash-command router and session/workspace binding resolver.
//!
//! Supported commands:
//! - `/help`              Show available commands
//! - `/new [title]`       Create and bind a new session in the current workspace
//! - `/list`              List sessions in the current workspace (frozen numbered list)
//! - `/switch <n|id>`     Switch the bound session by list number or ID prefix
//! - `/model [n|keyword]` List, search or switch the model for the bound session
//! - `/effort [level]`    Show or set the reasoning effort for the bound session
//! - `/permissions [mode]` Show or set the permission mode of the bound session
//! - `/mode`, `/skills`, `/mcp`, `/tools` Show or change the agent's settings
//! - `/projects [number|name]`  List projects or switch this chat to one
//! - `/workspace [path]`  The same command, also taking any folder (`realpath` validated)
//! - `/current`           Show current bound session & workspace
//! - `/cancel` / `/stop`  Cancel the active turn
//! - `/compact`           Compact context of the bound session

use crate::i18n::t;
use crate::agent_port::{
    AgentPort, ImRestartRequest, ModelCatalog, ModelInfo, ModelSelection, PromptMode, RestartSupport, SessionSummary,
};
use crate::channel::ChatTarget;
use crate::state::{ImStateStore, SessionBinding};
use crate::{ImError, ImResult};
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

#[derive(Debug, Clone)]
pub enum RouteOutcome {
    /// Immediate text reply to send back to the user (e.g. command output).
    Reply(String),
    /// Forward prompt to the agent on `session_id` (with optional notice sent first).
    Prompt {
        session_id: String,
        workspace_path: Option<PathBuf>,
        mode: PromptMode,
        notice: Option<String>,
    },
}

#[derive(Default)]
struct NumberedCache {
    sessions: HashMap<String, Vec<SessionSummary>>,
    models: HashMap<String, Vec<(String, String)>>, // (provider_id, model_id)
    projects: HashMap<String, Vec<PathBuf>>,
}

pub struct SessionRouter {
    agent: Arc<dyn AgentPort>,
    state: Arc<ImStateStore>,
    cache: Mutex<NumberedCache>,
    /// Sessions where the user answered an approval with "allow all this
    /// session". Keyed by `session_id`, so chats stay separate.
    allow_all: RwLock<HashSet<String>>,
}

impl SessionRouter {
    pub fn new(agent: Arc<dyn AgentPort>, state: Arc<ImStateStore>) -> Self {
        Self {
            agent,
            state,
            cache: Mutex::new(NumberedCache::default()),
            allow_all: RwLock::default(),
        }
    }

    pub(crate) async fn allow_all(&self, session_id: &str) {
        self.allow_all.write().await.insert(session_id.to_string());
    }

    pub(crate) async fn allows_all(&self, session_id: &str) -> bool {
        self.allow_all.read().await.contains(session_id)
    }

    /// Route an inbound user message (either a slash command or a normal prompt).
    pub async fn route(
        &self,
        target: &ChatTarget,
        raw_text: &str,
        has_attachments: bool,
    ) -> ImResult<RouteOutcome> {
        let conv_key = target.conversation_key();
        let owner_scope = ImStateStore::account_key(&target.channel_id, &target.account_id);
        let trimmed = raw_text.trim();

        // Only parse slash commands when there are no attachments and text starts with '/'.
        if !has_attachments && trimmed.starts_with('/') {
            let mut parts = trimmed.splitn(2, char::is_whitespace);
            let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
            let arg = parts.next().unwrap_or("").trim();

            match cmd.as_str() {
                "/help" | "/start" => return Ok(RouteOutcome::Reply(help_text())),
                "/current" | "/status" => {
                    return Ok(RouteOutcome::Reply(self.cmd_current(&conv_key).await));
                }
                "/new" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_new(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/list" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_list(&conv_key, &owner_scope).await?,
                    ));
                }
                "/switch" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_switch(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/resume" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_resume(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/model" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_model(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/effort" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_effort(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/permissions" | "/permission" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_permissions(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/skills" | "/mcp" | "/tools" | "/mode" => {
                    let (binding, _) = self.ensure_binding(&conv_key, &owner_scope).await?;
                    let workspace = binding.workspace_path.as_deref();
                    let reply = self.agent.settings_command(workspace, &cmd[1..], arg).await;
                    return Ok(RouteOutcome::Reply(reply.unwrap_or_else(|e| format!("❌ {e}"))));
                }
                "/projects" | "/project" | "/workspace" | "/ws" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_workspace(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/cancel" | "/stop" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_cancel(&conv_key).await?,
                    ));
                }
                "/compact" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_compact(&conv_key).await?,
                    ));
                }
                "/restart" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_restart(target, &conv_key, arg).await?,
                    ));
                }
                _ => {
                    // A mistyped command would only confuse the model. Anything else
                    // falls through as a prompt, so agent slash commands still work.
                    if let Some(meant) = COMMANDS.iter().find(|known| one_typo(&cmd, known)) {
                        return Ok(RouteOutcome::Reply(crate::tf!(
                            "There is no command {cmd}. Did you mean {meant}? Send /help for the list.",
                            "没有指令 {cmd}，你是想用 {meant} 吗？发送 /help 查看全部指令。"
                        )));
                    }
                }
            }
        }

        let (binding, notice) = self.ensure_binding(&conv_key, &owner_scope).await?;
        Ok(RouteOutcome::Prompt {
            session_id: binding.session_id,
            workspace_path: binding.workspace_path,
            mode: PromptMode::Queue,
            notice,
        })
    }

    async fn default_workspace_for(&self, owner_scope: &str) -> Option<PathBuf> {
        self.state
            .read(|s| {
                s.settings
                    .account_policies
                    .get(owner_scope)
                    .and_then(|p| p.default_workspace.clone())
                    .or_else(|| s.settings.default_workspace.clone())
            })
            .await
    }

    async fn ensure_binding(
        &self,
        conversation_key: &str,
        owner_scope: &str,
    ) -> ImResult<(SessionBinding, Option<String>)> {
        if let Some(existing) = self.state.get_binding(conversation_key).await {
            if self.agent.session_exists(&existing.session_id).await.unwrap_or(false) {
                let _ = self
                    .state
                    .record_session_owner(&existing.session_id, owner_scope)
                    .await;
                return Ok((existing, None));
            }
            // Previous session was deleted/missing; create a fresh one in the same workspace.
            let created = self
                .agent
                .create_session(None, existing.workspace_path.as_deref())
                .await?;
            self.state
                .record_session_owner(&created.session_id, owner_scope)
                .await?;
            let binding = SessionBinding {
                conversation_key: conversation_key.to_string(),
                session_id: created.session_id.clone(),
                workspace_path: created.workspace_path.or(existing.workspace_path),
                updated_at: Utc::now(),
            };
            self.state.set_binding(binding.clone()).await?;
            return Ok((
                binding,
                Some(crate::tf!(
                    "The previous session no longer exists; created and switched to session {}.",
                    "原会话已不存在，已自动新建并切换到会话 {}。",
                    short_id(&created.session_id)
                )),
            ));
        }

        let default_ws = self.default_workspace_for(owner_scope).await;
        let created = self
            .agent
            .create_session(None, default_ws.as_deref())
            .await?;
        self.state
            .record_session_owner(&created.session_id, owner_scope)
            .await?;
        let binding = SessionBinding {
            conversation_key: conversation_key.to_string(),
            session_id: created.session_id,
            workspace_path: created.workspace_path.or(default_ws),
            updated_at: Utc::now(),
        };
        self.state.set_binding(binding.clone()).await?;
        Ok((binding, None))
    }

    async fn cmd_current(&self, conv_key: &str) -> String {
        match self.state.get_binding(conv_key).await {
            Some(b) => {
                let ws = b
                    .workspace_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| t("(default)", "(默认)").to_string());
                crate::tf!(
                    "Current session: {}\nWorkspace: {}",
                    "当前绑定会话：{}\n工作区：{}",
                    b.session_id,
                    ws
                )
            }
            None => t(
                "No session yet; send any message or /new to create one.",
                "当前尚未绑定会话，发送任意消息或 /new 将自动创建。",
            )
            .to_string(),
        }
    }

    async fn cmd_new(&self, conv_key: &str, owner_scope: &str, title: &str) -> ImResult<String> {
        let ws = match self.state.get_binding(conv_key).await {
            Some(b) => b.workspace_path,
            None => self.default_workspace_for(owner_scope).await,
        };
        let title_opt = if title.is_empty() { None } else { Some(title) };
        let created = self.agent.create_session(title_opt, ws.as_deref()).await?;
        self.state
            .record_session_owner(&created.session_id, owner_scope)
            .await?;
        let binding = SessionBinding {
            conversation_key: conv_key.to_string(),
            session_id: created.session_id.clone(),
            workspace_path: created.workspace_path.or(ws),
            updated_at: Utc::now(),
        };
        self.state.set_binding(binding).await?;
        Ok(crate::tf!(
            "✅ Created and switched to session: {} ({})",
            "✅ 已新建并切换到会话：{}（{}）",
            created.title,
            &created.session_id
        ))
    }

    async fn cmd_list(&self, conv_key: &str, owner_scope: &str) -> ImResult<String> {
        let binding = self.state.get_binding(conv_key).await;
        let ws = binding.as_ref().and_then(|b| b.workspace_path.as_deref());
        let strict = self
            .state
            .read(|s| s.settings.strict_account_isolation)
            .await;

        let mut sessions = self.agent.list_sessions(ws).await?;
        sessions.retain(|s| !s.archived);
        if strict {
            let owned_ids: std::collections::HashSet<String> = self
                .state
                .read(|s| {
                    s.session_owners
                        .iter()
                        .filter(|(_, owner)| owner.as_str() == owner_scope)
                        .map(|(sid, _)| sid.clone())
                        .collect()
                })
                .await;
            sessions.retain(|s| owned_ids.contains(&s.session_id));
        }
        sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        sessions.truncate(15);

        if sessions.is_empty() {
            return Ok(t("No sessions yet; use /new to create one.", "暂无会话，使用 /new 创建新会话。").to_string());
        }

        let current_id = binding.as_ref().map(|b| b.session_id.as_str());
        let mut out = String::from(t(
            "Sessions (reply `/switch NUMBER` to switch):\n",
            "会话列表（回复 `/switch 编号` 切换）：\n",
        ));
        for (i, s) in sessions.iter().enumerate() {
            let mark = if Some(s.session_id.as_str()) == current_id {
                " *"
            } else {
                ""
            };
            out.push_str(&format!(
                "\n{}. {} [{}]{}",
                i + 1,
                s.title,
                short_id(&s.session_id),
                mark
            ));
        }

        self.cache
            .lock()
            .await
            .sessions
            .insert(conv_key.to_string(), sessions);
        Ok(out)
    }

    async fn cmd_switch(&self, conv_key: &str, owner_scope: &str, arg: &str) -> ImResult<String> {
        if arg.is_empty() {
            return Ok(t("Usage: /switch <number or session ID prefix>", "用法：/switch <编号 或 会话ID前缀>").to_string());
        }

        let strict = self
            .state
            .read(|s| s.settings.strict_account_isolation)
            .await;
        let cached = self
            .cache
            .lock()
            .await
            .sessions
            .get(conv_key)
            .cloned()
            .unwrap_or_default();

        let target: Option<SessionSummary> = if let Ok(idx) = arg.parse::<usize>() {
            if idx >= 1 && idx <= cached.len() {
                Some(cached[idx - 1].clone())
            } else {
                None
            }
        } else {
            let mut pool = if cached.is_empty() {
                self.agent.list_sessions(None).await?
            } else {
                cached
            };
            if strict {
                let owned_ids: std::collections::HashSet<String> = self
                    .state
                    .read(|s| {
                        s.session_owners
                            .iter()
                            .filter(|(_, owner)| owner.as_str() == owner_scope)
                            .map(|(sid, _)| sid.clone())
                            .collect()
                    })
                    .await;
                pool.retain(|s| owned_ids.contains(&s.session_id));
            }
            let matches: Vec<_> = pool
                .into_iter()
                .filter(|s| s.session_id.starts_with(arg) || s.title.contains(arg))
                .collect();
            if matches.len() > 1 {
                return Ok(crate::tf!(
                    "{} sessions match; enter a more specific number or ID prefix.",
                    "匹配到 {} 个会话，请输入更具体的编号或 ID 前缀。",
                    matches.len()
                ));
            }
            matches.into_iter().next()
        };

        let Some(chosen) = target else {
            return Ok(crate::tf!("Session `{arg}` not found; send /list to see the list.", "未找到会话 `{arg}`，请先发送 /list 查看列表。"));
        };

        if strict && !self.state.is_session_owned_by(&chosen.session_id, owner_scope).await {
            return Ok(t("⛔ You cannot switch to another account's session.", "⛔ 无权切换到其他账号的会话。").to_string());
        }

        let binding = SessionBinding {
            conversation_key: conv_key.to_string(),
            session_id: chosen.session_id.clone(),
            workspace_path: chosen.workspace_path,
            updated_at: Utc::now(),
        };
        self.state.set_binding(binding).await?;
        Ok(crate::tf!(
            "✅ Switched to session: {} ({})",
            "✅ 已切换到会话：{}（{}）",
            chosen.title,
            short_id(&chosen.session_id)
        ))
    }

    async fn cmd_resume(&self, conv_key: &str, owner_scope: &str, arg: &str) -> ImResult<String> {
        let trimmed = arg.trim();
        let binding = self.state.get_binding(conv_key).await;
        let strict = self
            .state
            .read(|s| s.settings.strict_account_isolation)
            .await;
        let owners = self
            .state
            .read(|s| s.session_owners.clone())
            .await;
        let can_access = |sid: &str| -> bool {
            if !strict {
                return true;
            }
            match owners.get(sid) {
                None => true,
                Some(owner) => owner == owner_scope,
            }
        };

        // No argument (or `all` / `--all`): list resumable sessions like `dcl /resume`.
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") || trimmed == "--all" {
            let show_all = trimmed.eq_ignore_ascii_case("all") || trimmed == "--all";
            let ws = if show_all {
                None
            } else {
                binding.as_ref().and_then(|b| b.workspace_path.as_deref())
            };
            let mut sessions = self.agent.list_sessions(ws).await?;
            sessions.retain(|s| !s.archived && can_access(&s.session_id));
            if sessions.is_empty() && ws.is_some() {
                sessions = self.agent.list_sessions(None).await?;
                sessions.retain(|s| !s.archived && can_access(&s.session_id));
            }
            sessions.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| a.session_id.cmp(&b.session_id))
            });
            sessions.truncate(15);

            if sessions.is_empty() {
                return Ok(t(
                    "No resumable sessions found; use /new to create one.",
                    "暂无可恢复的会话，使用 /new 创建新会话。",
                )
                .to_string());
            }

            let current_id = binding.as_ref().map(|b| b.session_id.as_str());
            let mut out = String::from(t(
                "Resumable sessions (reply `/resume NUMBER` or `/resume ID`, `/resume all` for all workspaces):\n",
                "可恢复会话（回复 `/resume 编号` 或 `/resume 会话ID` 恢复，`/resume all` 查看全部工作区）：\n",
            ));
            for (i, s) in sessions.iter().enumerate() {
                let mark = if Some(s.session_id.as_str()) == current_id {
                    " *"
                } else {
                    ""
                };
                let ws_suffix = s
                    .workspace_path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .map(|n| format!(" · {n}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "\n{}. {} [{}]{}{}",
                    i + 1,
                    s.title,
                    short_id(&s.session_id),
                    ws_suffix,
                    mark
                ));
            }

            self.cache
                .lock()
                .await
                .sessions
                .insert(conv_key.to_string(), sessions);
            return Ok(out);
        }

        let cached = self
            .cache
            .lock()
            .await
            .sessions
            .get(conv_key)
            .cloned()
            .unwrap_or_default();

        let target: Option<SessionSummary> = if let Ok(idx) = trimmed.parse::<usize>() {
            if idx >= 1 && idx <= cached.len() {
                Some(cached[idx - 1].clone())
            } else {
                None
            }
        } else {
            let mut pool = self.agent.list_sessions(None).await?;
            pool.retain(|s| !s.archived);
            // Exact ID match first (even before prefix/title matching).
            if let Some(exact) = pool.iter().find(|s| s.session_id == trimmed).cloned() {
                Some(exact)
            } else {
                let visible: Vec<_> = pool
                    .into_iter()
                    .filter(|s| can_access(&s.session_id))
                    .collect();
                let prefix_matches: Vec<_> = visible
                    .iter()
                    .filter(|s| s.session_id.starts_with(trimmed))
                    .cloned()
                    .collect();
                if prefix_matches.len() == 1 {
                    prefix_matches.into_iter().next()
                } else if prefix_matches.len() > 1 {
                    return Ok(crate::tf!(
                        "{} sessions match `{}`; enter a more specific number or session ID.",
                        "匹配到 {} 个以 `{}` 开头的会话，请输入更具体的编号或会话 ID。",
                        prefix_matches.len(),
                        trimmed
                    ));
                } else {
                    let title_matches: Vec<_> = visible
                        .into_iter()
                        .filter(|s| s.title.contains(trimmed))
                        .collect();
                    if title_matches.len() > 1 {
                        return Ok(crate::tf!(
                            "{} sessions match `{}`; enter a more specific number or session ID.",
                            "匹配到 {} 个包含 `{}` 的会话，请输入更具体的编号或会话 ID。",
                            title_matches.len(),
                            trimmed
                        ));
                    }
                    title_matches.into_iter().next()
                }
            }
        };

        let Some(chosen) = target else {
            return Ok(crate::tf!(
                "Session `{trimmed}` not found; send /resume to see resumable sessions.",
                "未找到会话 `{trimmed}`，请先发送 /resume 查看可恢复会话列表。"
            ));
        };

        if !can_access(&chosen.session_id) {
            return Ok(t(
                "⛔ You cannot resume another account's session.",
                "⛔ 无权恢复其他账号的会话。",
            )
            .to_string());
        }

        let ws_display = chosen
            .workspace_path
            .as_ref()
            .map(|p| p.display().to_string());
        let binding = SessionBinding {
            conversation_key: conv_key.to_string(),
            session_id: chosen.session_id.clone(),
            workspace_path: chosen.workspace_path,
            updated_at: Utc::now(),
        };
        self.state.set_binding(binding).await?;
        let mut reply = crate::tf!(
            "✅ Resumed session: {} ({}) — waiting for input.",
            "✅ 已恢复会话：{}（{}），等待输入。",
            chosen.title,
            chosen.session_id
        );
        if let Some(ws) = ws_display {
            reply.push_str(&format!("\nWorkspace: {ws}"));
        }
        Ok(reply)
    }

    async fn cmd_model(&self, conv_key: &str, owner_scope: &str, arg: &str) -> ImResult<String> {
        let (binding, _) = self.ensure_binding(conv_key, owner_scope).await?;
        let catalog = self.agent.list_models(Some(&binding.session_id)).await?;

        let current_effort = catalog
            .current
            .as_ref()
            .and_then(|m| m.reasoning_effort.as_deref())
            .filter(|e| !e.trim().is_empty());

        let preserved_effort = current_effort.map(str::to_string);
        let (query, page) = split_page(arg);
        if page.is_none() && !query.is_empty() && catalog.models.is_empty() {
            // Nothing to check the name against: let the host resolve it.
            let selection = ModelSelection {
                provider_id: None,
                model_id: query.to_string(),
                reasoning_effort: preserved_effort,
            };
            let applied = self.agent.select_model(&binding.session_id, selection).await?;
            return Ok(crate::tf!("✅ Switched model to: {}", "✅ 已切换模型为：{}", applied.model_id));
        }

        // A number refers to the list the user saw last; `/model` shows every
        // model's position in the whole catalog, so pages and searches agree.
        let chosen = if page.is_some() || query.is_empty() {
            None
        } else if let Ok(number) = query.parse::<usize>() {
            let shown = self.cache.lock().await.models.get(conv_key).cloned();
            let key = match &shown {
                Some(list) => number.checked_sub(1).and_then(|i| list.get(i)).cloned(),
                None => number
                    .checked_sub(1)
                    .and_then(|i| catalog.models.get(i))
                    .map(|m| (m.provider_id.clone(), m.model_id.clone())),
            };
            let found = key.and_then(|(provider, model)| {
                catalog
                    .models
                    .iter()
                    .find(|m| m.provider_id == provider && m.model_id == model)
            });
            if found.is_none() {
                return Ok(crate::tf!(
                    "Model number `{query}` is invalid; send /model to see the list.",
                    "模型编号 `{query}` 无效，请先发送 /model 查看列表。"
                ));
            }
            found
        } else {
            match matching_models(&catalog.models, query).as_slice() {
                [only] => Some(&catalog.models[*only]),
                _ => None,
            }
        };

        let Some(model) = chosen else {
            let found = matching_models(&catalog.models, query);
            if found.is_empty() && !query.is_empty() {
                return Ok(crate::tf!(
                    "No model matches `{query}`; send /model to see the list.",
                    "没有匹配 `{query}` 的模型，请发送 /model 查看列表。"
                ));
            }
            self.cache.lock().await.models.insert(
                conv_key.to_string(),
                catalog
                    .models
                    .iter()
                    .map(|m| (m.provider_id.clone(), m.model_id.clone()))
                    .collect(),
            );
            return Ok(model_page(&catalog, &found, query, page.unwrap_or(1)));
        };
        let selection = ModelSelection {
            provider_id: Some(model.provider_id.clone()),
            model_id: model.model_id.clone(),
            reasoning_effort: preserved_effort,
        };

        let applied = self
            .agent
            .select_model(&binding.session_id, selection)
            .await?;
        Ok(crate::tf!("✅ Switched model to: {}", "✅ 已切换模型为：{}", applied.model_id))
    }

    async fn cmd_effort(&self, conv_key: &str, owner_scope: &str, arg: &str) -> ImResult<String> {
        const EFFORTS: [&str; 7] = ["default", "off", "low", "medium", "high", "xhigh", "max"];
        let (binding, _) = self.ensure_binding(conv_key, owner_scope).await?;
        let catalog = self.agent.list_models(Some(&binding.session_id)).await?;

        if arg.is_empty() {
            let current = catalog
                .current
                .as_ref()
                .and_then(|m| m.reasoning_effort.as_deref())
                .filter(|e| !e.trim().is_empty())
                .unwrap_or("default");
            return Ok(crate::tf!(
                "Current effort: {current}\nAvailable efforts: {}\nUsage: /effort <level>",
                "当前推理强度：{current}\n可选强度：{}\n用法：/effort <强度>",
                EFFORTS.join(", ")
            ));
        }

        let level = arg.trim().to_ascii_lowercase();
        if !EFFORTS.contains(&level.as_str()) {
            return Ok(crate::tf!(
                "Invalid effort `{arg}`.\nAvailable efforts: {}\nUsage: /effort <level>",
                "无效的推理强度 `{arg}`。\n可选强度：{}\n用法：/effort <强度>",
                EFFORTS.join(", ")
            ));
        }

        let current = catalog.current.unwrap_or_else(|| ModelSelection {
            provider_id: catalog.models.first().map(|m| m.provider_id.clone()),
            model_id: catalog
                .models
                .first()
                .map(|m| m.model_id.clone())
                .unwrap_or_else(|| "default".to_string()),
            reasoning_effort: None,
        });
        let new_effort = (level != "default").then(|| level.clone());
        let selection = ModelSelection {
            provider_id: current.provider_id,
            model_id: current.model_id,
            reasoning_effort: new_effort,
        };
        let applied = self
            .agent
            .select_model(&binding.session_id, selection)
            .await?;
        let applied_label = applied
            .reasoning_effort
            .as_deref()
            .filter(|e| !e.trim().is_empty())
            .unwrap_or("default");
        Ok(crate::tf!(
            "✅ Set effort for {} to: {}",
            "✅ 已将 {} 的推理强度设置为：{}",
            applied.model_id,
            applied_label
        ))
    }

    async fn cmd_permissions(&self, conv_key: &str, owner_scope: &str, arg: &str) -> ImResult<String> {
        let (binding, _) = self.ensure_binding(conv_key, owner_scope).await?;
        let session = &binding.session_id;
        let change = (!arg.is_empty()).then_some(arg);
        let view = match self.agent.permission_mode(session, change).await {
            Ok(view) => view,
            Err(e) => {
                return Ok(crate::tf!(
                    "❌ {e}\nSend /permissions to see the modes.",
                    "❌ {e}\n发送 /permissions 查看可用模式。"
                ));
            }
        };
        let mode = view.mode.as_str();
        if change.is_some() {
            // The chosen mode decides from now on, not an earlier "allow all".
            self.allow_all.write().await.remove(session);
            let mut out = crate::tf!(
                "✅ Permission mode of this session: {mode}",
                "✅ 本会话的权限模式：{mode}"
            );
            if mode == "bypass" {
                out.push_str(t(
                    "\n⚠️ Tools now run without asking. Everyone who can write to the bot in this chat can use them.",
                    "\n⚠️ 工具将不再询问直接执行，此聊天中能给机器人发消息的人都可以使用。",
                ));
            }
            return Ok(out);
        }
        let mut out = crate::tf!(
            "Permission mode of this session: {mode}\n",
            "本会话的权限模式：{mode}\n"
        );
        if self.allows_all(session).await {
            out.push_str(t(
                "You chose \"allow all this session\", so nothing asks; setting a mode ends that.\n",
                "你已选择“本会话允许所有权限”，因此不再询问；重新设置模式即可取消。\n",
            ));
        }
        for (name, english, chinese) in PERMISSION_MODES {
            if name == "bypass" && !view.bypass_available {
                continue;
            }
            let mark = if name == mode { " *" } else { "" };
            out.push_str(&format!("\n{name} — {}{mark}", t(english, chinese)));
        }
        out.push_str(t("\n\nSet: `/permissions MODE`", "\n\n设置：`/permissions 模式`"));
        Ok(out)
    }

    async fn cmd_workspace(
        &self,
        conv_key: &str,
        owner_scope: &str,
        arg: &str,
    ) -> ImResult<String> {
        let allowed_roots: Vec<PathBuf> = self
            .state
            .read(|s| {
                s.settings
                    .account_policies
                    .get(owner_scope)
                    .map(|p| p.allowed_workspace_roots.clone())
                    .unwrap_or_default()
            })
            .await;
        let allowed = |path: &Path| {
            allowed_roots.is_empty()
                || allowed_roots.iter().any(|root| {
                    std::fs::canonicalize(root).is_ok_and(|root| path.starts_with(root))
                })
        };
        let (query, page) = split_page(arg);
        let typed = Path::new(arg);
        let canonical = if page.is_none() && typed.is_absolute() {
            validate_workspace_path(typed)?
        } else {
            let mut projects = self.projects().await?;
            projects.retain(|(path, _)| allowed(path));
            let chosen = if let (Ok(number), None) = (query.parse::<usize>(), page) {
                // The number belongs to the list this chat saw last.
                let shown = self.cache.lock().await.projects.get(conv_key).cloned();
                let paths =
                    shown.unwrap_or_else(|| projects.iter().map(|(path, _)| path.clone()).collect());
                let Some(path) = number.checked_sub(1).and_then(|i| paths.get(i)) else {
                    return Ok(crate::tf!(
                        "Project number `{query}` is invalid; send /projects to see the list.",
                        "工程编号 `{query}` 无效，请先发送 /projects 查看列表。"
                    ));
                };
                Some(path.clone())
            } else {
                let wanted = query.to_lowercase();
                let named = |exact: bool| -> Vec<(PathBuf, String)> {
                    let fits = |name: &str| {
                        let name = name.to_lowercase();
                        if exact { name == wanted } else { name.contains(&wanted) }
                    };
                    projects
                        .iter()
                        .filter(|(path, title)| fits(title) || fits(&folder_name(path)))
                        .cloned()
                        .collect()
                };
                if !wanted.is_empty() {
                    let exact = named(true);
                    projects = if exact.is_empty() { named(false) } else { exact };
                }
                match projects.as_slice() {
                    [(path, _)] if !wanted.is_empty() && page.is_none() => Some(path.clone()),
                    [] if !wanted.is_empty() => {
                        return Ok(crate::tf!(
                            "No project matches `{query}`. Send /projects to see all of them, or /workspace with an absolute path.",
                            "没有名称包含 `{query}` 的工程。发送 /projects 查看全部，或用 /workspace 加绝对路径。"
                        ));
                    }
                    _ => None,
                }
            };
            let Some(path) = chosen else {
                let current = self.state.get_binding(conv_key).await.and_then(|b| b.workspace_path);
                let text = project_list(&projects, current.as_deref(), query, page.unwrap_or(1));
                let paths = projects.into_iter().map(|(path, _)| path).collect();
                self.cache.lock().await.projects.insert(conv_key.to_string(), paths);
                return Ok(text);
            };
            validate_workspace_path(&path)?
        };
        if !allowed_roots.is_empty() {
            if !allowed(&canonical) {
                return Err(ImError::InvalidWorkspace(format!(
                    "path {} is outside this account's allowed workspace roots",
                    canonical.display()
                )));
            }
        }

        let created = self.agent.create_session(None, Some(&canonical)).await?;
        self.state
            .record_session_owner(&created.session_id, owner_scope)
            .await?;
        let binding = SessionBinding {
            conversation_key: conv_key.to_string(),
            session_id: created.session_id.clone(),
            workspace_path: Some(canonical.clone()),
            updated_at: Utc::now(),
        };
        self.state.set_binding(binding).await?;
        Ok(crate::tf!(
            "✅ Switched to `{}` with new session {}. Send /resume to continue an earlier session there.",
            "✅ 已切换到 `{}`，并新建会话 {}。发送 /resume 可继续这里以前的会话。",
            canonical.display(),
            short_id(&created.session_id)
        ))
    }

    /// Every project folder that still exists, the one used last first. Folders
    /// made for one task, in the temporary or a hidden directory, are left out.
    async fn projects(&self) -> ImResult<Vec<(PathBuf, String)>> {
        let mut found: HashMap<PathBuf, (String, Option<chrono::DateTime<Utc>>)> = HashMap::new();
        let temporary = std::env::temp_dir();
        let temporary = temporary.canonicalize().unwrap_or(temporary);
        let mut add = |path: &Path, title: Option<String>, used: Option<chrono::DateTime<Utc>>| {
            let hidden = path
                .components()
                .any(|part| part.as_os_str().to_string_lossy().starts_with('.'));
            let Ok(path) = path.canonicalize() else { return };
            if hidden || !path.is_dir() || path.starts_with(&temporary) || path.parent().is_none() {
                return;
            }
            let entry = found.entry(path.clone()).or_insert_with(|| (folder_name(&path), None));
            if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
                entry.0 = title;
            }
            entry.1 = entry.1.max(used);
        };
        for project in self.agent.list_workspaces().await? {
            add(&project.path, Some(project.title), None);
        }
        for session in self.agent.list_sessions(None).await? {
            if let Some(path) = &session.workspace_path {
                add(path, None, Some(session.updated_at));
            }
        }
        let mut list: Vec<_> = found.into_iter().collect();
        list.sort_by(|(a, (_, used_a)), (b, (_, used_b))| used_b.cmp(used_a).then_with(|| a.cmp(b)));
        Ok(list.into_iter().map(|(path, (title, _))| (path, title)).collect())
    }

    async fn cmd_cancel(&self, conv_key: &str) -> ImResult<String> {
        let Some(binding) = self.state.get_binding(conv_key).await else {
            return Ok(t("No session is bound.", "当前没有绑定会话。").to_string());
        };
        self.agent.cancel(&binding.session_id).await?;
        Ok(t("🛑 Stop requested.", "🛑 已发送中断信号。").to_string())
    }

    async fn cmd_compact(&self, conv_key: &str) -> ImResult<String> {
        let Some(binding) = self.state.get_binding(conv_key).await else {
            return Ok(t("No session is bound.", "当前没有绑定会话。").to_string());
        };
        let summary = self.agent.compact(&binding.session_id).await?;
        Ok(crate::tf!("🗜️ Context compacted: {summary}", "🗜️ 上下文压缩完成：{summary}"))
    }

    async fn cmd_restart(
        &self,
        target: &ChatTarget,
        conv_key: &str,
        arg: &str,
    ) -> ImResult<String> {
        if !arg.trim().is_empty() {
            return Ok(t("Usage: /restart", "用法：/restart").to_string());
        }
        let binding = self.state.get_binding(conv_key).await;
        let req = ImRestartRequest {
            target: target.clone(),
            session_id: binding.as_ref().map(|b| b.session_id.clone()),
            workspace_path: binding.and_then(|b| b.workspace_path),
            auto_continue: false,
            reason: None,
        };
        match self.agent.request_restart(req).await? {
            RestartSupport::Scheduled => {
                Ok(t("🔄 Restarting `dcl im run`…", "🔄 正在重启 `dcl im run`…").to_string())
            }
            RestartSupport::Unsupported(msg) => Ok(msg),
        }
    }
}

/// Permission modes of `/permissions`: name, English and Chinese description.
const PERMISSION_MODES: [(&str, &str, &str); 6] = [
    ("ask", "ask before edits and commands", "编辑和执行命令前询问"),
    ("accept-edits", "edit files without asking, ask for the rest", "自动允许编辑文件，其他操作询问"),
    ("plan", "read only, make a plan", "只读，先做计划"),
    ("auto", "a model checks risky calls, or you are asked", "由模型判断有风险的操作，无法判断时询问你"),
    ("dont-ask", "deny whatever would ask", "需要询问的操作直接拒绝"),
    ("bypass", "allow everything, deny rules still apply", "全部允许，仍遵守拒绝规则"),
];

/// Commands a mistyped one is compared with.
const COMMANDS: [&str; 21] = [
    "/help", "/current", "/status", "/new", "/list", "/switch", "/resume", "/model", "/effort",
    "/permissions", "/mode", "/skills", "/mcp", "/tools", "/projects", "/workspace", "/compact",
    "/restart", "/cancel", "/stop", "/start",
];

/// Whether one letter was added, left out, changed, or swapped with the next.
fn one_typo(typed: &str, known: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (typed.chars().collect(), known.chars().collect());
    // Short names are one letter away from too many words.
    if b.len() < 5 || a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[same..], &b[same..]);
    match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Greater => a[1..] == *b,
        std::cmp::Ordering::Less => *a == b[1..],
        std::cmp::Ordering::Equal => {
            !a.is_empty()
                && (a[1..] == b[1..]
                    || (a.len() > 1 && a[0] == b[1] && a[1] == b[0] && a[2..] == b[2..]))
        }
    }
}

/// Validate a workspace path: must be absolute, exist, be a directory, and not root.
pub fn validate_workspace_path(path: &Path) -> ImResult<PathBuf> {
    if !path.is_absolute() {
        return Err(ImError::InvalidWorkspace(
            "workspace path must be absolute".into(),
        ));
    }
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| ImError::InvalidWorkspace(format!("cannot resolve {}: {e}", path.display())))?;
    if !canonical.is_dir() {
        return Err(ImError::InvalidWorkspace(format!(
            "{} is not a directory",
            canonical.display()
        )));
    }
    if canonical.parent().is_none() {
        return Err(ImError::InvalidWorkspace(
            "filesystem root cannot be used as workspace".into(),
        ));
    }
    Ok(canonical)
}

/// Models per `/model` message; more than this is hard to read on a phone.
const MODELS_PER_PAGE: usize = 20;
const PROJECTS_PER_PAGE: usize = 20;

fn folder_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

fn project_list(
    projects: &[(PathBuf, String)],
    current: Option<&Path>,
    query: &str,
    page: usize,
) -> String {
    if projects.is_empty() {
        return t(
            "No projects yet. Send /workspace with the absolute path of a folder.",
            "还没有工程。发送 /workspace 加目录的绝对路径即可开始。",
        )
        .to_string();
    }
    let pages = projects.len().div_ceil(PROJECTS_PER_PAGE);
    let page = page.clamp(1, pages);
    let mut out = crate::tf!("Projects ({}):", "工程（{} 个）：", projects.len());
    for (i, (path, title)) in
        projects.iter().enumerate().skip((page - 1) * PROJECTS_PER_PAGE).take(PROJECTS_PER_PAGE)
    {
        let mark = if current == Some(path) { " *" } else { "" };
        out.push_str(&format!("\n{}. {title}{mark}\n    {}", i + 1, path.display()));
    }
    if let Some(current) = current.filter(|c| !projects.iter().any(|(path, _)| path == c)) {
        out.push_str(&crate::tf!("\nNow in: {}", "\n当前目录：{}", current.display()));
    }
    out.push_str(t(
        "\n\nSwitch: /projects <number or name>, or /workspace <absolute path>",
        "\n\n切换：/projects <编号或名称>，或 /workspace <绝对路径>",
    ));
    if page < pages {
        let more = format!("/projects {query} page {}", page + 1).replace("  ", " ");
        out.push_str(&crate::tf!("\nMore: {more}", "\n下一页：{more}"));
    }
    out
}

/// Split a trailing `page N` (or `第N页`) off a `/model` argument.
fn split_page(arg: &str) -> (&str, Option<usize>) {
    let arg = arg.trim();
    let (head, last) = match arg.rsplit_once(char::is_whitespace) {
        Some((head, last)) => (head.trim_end(), last),
        None => ("", arg),
    };
    if let Some(page) = last
        .strip_prefix('第')
        .and_then(|rest| rest.strip_suffix('页'))
        .and_then(|n| n.parse().ok())
    {
        return (head, Some(page));
    }
    let Ok(page) = last.parse() else {
        return (arg, None);
    };
    let (query, word) = match head.rsplit_once(char::is_whitespace) {
        Some((query, word)) => (query.trim_end(), word),
        None => ("", head),
    };
    if word.eq_ignore_ascii_case("page") || word == "页" {
        (query, Some(page))
    } else {
        (arg, None)
    }
}

/// Catalog positions matching `query`: exact IDs or names win, otherwise every
/// word must occur in the provider, name or ID. An empty query matches all.
fn matching_models(models: &[ModelInfo], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let exact: Vec<usize> = (0..models.len())
        .filter(|&i| {
            let m = &models[i];
            let id = m.model_id.to_lowercase();
            let provider = m.provider_id.to_lowercase();
            query == id
                || query == format!("{provider}::{id}")
                || query == format!("{provider}:{id}")
                || query == m.display_name.to_lowercase()
        })
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    (0..models.len())
        .filter(|&i| {
            let m = &models[i];
            let text = format!("{} {} {}", m.provider_id, m.display_name, m.model_id).to_lowercase();
            query.split_whitespace().all(|word| text.contains(word))
        })
        .collect()
}

fn model_page(catalog: &ModelCatalog, found: &[usize], query: &str, page: usize) -> String {
    let current = catalog.current.as_ref();
    let current_effort = current
        .and_then(|m| m.reasoning_effort.as_deref())
        .filter(|e| !e.trim().is_empty());
    let name = current.map_or(t("(default)", "(默认)"), |m| m.model_id.as_str());
    let effort = current_effort.unwrap_or("default");
    let mut out = if query.is_empty() {
        crate::tf!(
            "Current model: {name} ({effort})\nAvailable models (reply `/model NUMBER` to switch):\n",
            "当前模型：{name}（{effort}）\n可用模型（回复 `/model 编号` 切换）：\n"
        )
    } else {
        crate::tf!(
            "Models matching `{query}` (reply `/model NUMBER` to switch):\n",
            "匹配 `{query}` 的模型（回复 `/model 编号` 切换）：\n"
        )
    };
    let pages = found.len().div_ceil(MODELS_PER_PAGE).max(1);
    let page = page.clamp(1, pages);
    for &i in found.iter().skip((page - 1) * MODELS_PER_PAGE).take(MODELS_PER_PAGE) {
        let m = &catalog.models[i];
        let is_current = current.is_some_and(|c| {
            c.model_id == m.model_id
                && c.provider_id.as_deref().map_or(true, |p| p == m.provider_id)
        });
        let effort = current_effort
            .filter(|_| is_current)
            .or_else(|| m.effort.as_deref().filter(|e| !e.trim().is_empty()))
            .unwrap_or("default");
        let mark = if is_current { " *" } else { "" };
        out.push_str(&format!("\n{}. {} ({}){}", i + 1, m.display_name, effort, mark));
    }
    if pages > 1 {
        let total = found.len();
        out.push_str(&crate::tf!(
            "\n\nPage {page}/{pages}, {total} models.",
            "\n\n第 {page}/{pages} 页，共 {total} 个。"
        ));
        if page < pages {
            let prefix = if query.is_empty() { String::new() } else { format!("{query} ") };
            let next = page + 1;
            out.push_str(&crate::tf!(
                "\nNext page: `/model {prefix}page {next}`",
                "\n下一页：`/model {prefix}page {next}`"
            ));
        }
        if query.is_empty() {
            out.push_str(t("\nSearch: `/model KEYWORD`", "\n搜索：`/model 关键字`"));
        }
    }
    out
}

fn short_id(id: &str) -> &str {
    let end = id.char_indices().nth(6).map(|(i, _)| i).unwrap_or(id.len());
    &id[..end]
}

fn help_text() -> String {
    help_text_in(crate::i18n::is_chinese())
}

fn help_text_in(chinese: bool) -> String {
    if !chinese {
        return [
            "DeepSeek Code IM commands:",
            "/new [title]       New session",
            "/list              List sessions",
            "/switch <number>   Switch session",
            "/model [number|keyword] Show, find or switch model",
            "/effort [level]    Show or set reasoning effort",
            "/permissions [mode] Show or set this session's permission mode",
            "/mode [ID]         Show or switch the workspace's mode",
            "/skills [name] [state] Show or set skills",
            "/mcp [name] [state] Show or set MCP servers",
            "/tools [name] [state] Show or set built-in tools",
            "/projects [number|name] List or switch projects",
            "/workspace <path>  Work in another folder",
            "/current           Show current session",
            "/compact           Compact context",
            "/restart           Restart the IM service",
            "/cancel            Stop the current reply",
            "/help              Show this help",
        ]
        .join("\n");
    }
    [
        "DeepSeek Code IM 指令：",
        "/new [标题]      新建会话",
        "/list            查看会话列表",
        "/switch <编号>   切换会话",
        "/model [编号|关键字] 查看、搜索或切换模型",
        "/effort [强度]   查看或设置推理强度",
        "/permissions [模式] 查看或设置本会话的权限",
        "/mode [ID]       查看或切换工作区模式",
        "/skills [名称] [状态] 查看或设置技能",
        "/mcp [名称] [状态] 查看或设置 MCP 服务器",
        "/tools [名称] [状态] 查看或设置内置工具",
        "/projects [编号|名称] 查看或切换工程",
        "/workspace <路径> 切换到其他目录",
        "/current         查看当前会话",
        "/compact         压缩上下文",
        "/restart         重启 IM 服务",
        "/cancel          停止当前生成",
        "/help            显示帮助",
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_lists_the_same_commands_in_both_languages() {
        let (en, zh) = (help_text_in(false), help_text_in(true));
        assert!(en.starts_with("DeepSeek Code IM commands:") && zh.starts_with("DeepSeek Code IM 指令："));
        let commands = |text: &str| text.lines().skip(1).map(|l| l.split_whitespace().next().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(commands(&en), commands(&zh));
        assert!(!en.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "{en}");
    }
    use crate::agent_port::{
        AgentTurnEvent, PermissionDecision, PermissionModeView, PromptInput, QuestionAnswer,
        WorkspaceInfo,
    };
    use async_trait::async_trait;
    use futures::stream::BoxStream;

    #[derive(Default)]
    struct MockAgent {
        sessions: Mutex<Vec<SessionSummary>>,
        models: Mutex<Vec<ModelInfo>>,
        selected: Mutex<HashMap<String, ModelSelection>>,
        permissions: Mutex<HashMap<String, String>>,
    }

    #[async_trait]
    impl AgentPort for MockAgent {
        async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> {
            Ok(vec![])
        }
        async fn list_sessions(&self, _ws: Option<&Path>) -> ImResult<Vec<SessionSummary>> {
            Ok(self.sessions.lock().await.clone())
        }
        async fn create_session(
            &self,
            title: Option<&str>,
            workspace: Option<&Path>,
        ) -> ImResult<SessionSummary> {
            let mut list = self.sessions.lock().await;
            let s = SessionSummary {
                session_id: format!("sess-{:04}", list.len() + 1),
                title: title.unwrap_or("untitled").to_string(),
                workspace_path: workspace.map(|p| p.to_path_buf()),
                updated_at: Utc::now(),
                archived: false,
            };
            list.push(s.clone());
            Ok(s)
        }
        async fn session_exists(&self, id: &str) -> ImResult<bool> {
            Ok(self.sessions.lock().await.iter().any(|s| s.session_id == id))
        }
        async fn list_models(&self, session_id: Option<&str>) -> ImResult<ModelCatalog> {
            let models = self.models.lock().await.clone();
            let current = match session_id {
                Some(sid) => self.selected.lock().await.get(sid).cloned().or_else(|| {
                    models.first().map(|m| ModelSelection {
                        provider_id: Some(m.provider_id.clone()),
                        model_id: m.model_id.clone(),
                        reasoning_effort: m.effort.clone(),
                    })
                }),
                None => None,
            };
            Ok(ModelCatalog { current, models })
        }
        async fn select_model(&self, sid: &str, sel: ModelSelection) -> ImResult<ModelSelection> {
            self.selected.lock().await.insert(sid.to_string(), sel.clone());
            Ok(sel)
        }
        async fn prompt(&self, _: &str, _: PromptInput) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
            Ok(Box::pin(futures::stream::empty()))
        }
        async fn permission_mode(&self, sid: &str, change: Option<&str>) -> ImResult<PermissionModeView> {
            let mut modes = self.permissions.lock().await;
            if let Some(mode) = change {
                if mode == "nonsense" {
                    return Err(ImError::Protocol("unknown mode".into()));
                }
                modes.insert(sid.into(), mode.into());
            }
            let mode = modes.get(sid).cloned().unwrap_or_else(|| "auto".into());
            Ok(PermissionModeView { mode, bypass_available: true })
        }
        async fn settings_command(&self, ws: Option<&Path>, command: &str, arg: &str) -> ImResult<String> {
            Ok(format!("{command}|{arg}|{}", ws.is_some()))
        }
        async fn cancel(&self, _: &str) -> ImResult<()> {
            Ok(())
        }
        async fn compact(&self, _: &str) -> ImResult<String> {
            Ok("ok".into())
        }
        async fn respond_permission(&self, _: &str, _: &str, _: PermissionDecision) -> ImResult<()> {
            Ok(())
        }
        async fn respond_question(&self, _: &str, _: &str, _: QuestionAnswer) -> ImResult<()> {
            Ok(())
        }
    }

    #[test]
    fn only_one_letter_mistakes_are_typos() {
        for (typed, known) in [("/modell", "/model"), ("/skill", "/skills"), ("/mdoe", "/mode"), ("/hepl", "/help"), ("/tool", "/tools")] {
            assert!(one_typo(typed, known), "{typed}");
        }
        for (typed, known) in [("/review", "/resume"), ("/tmp/x", "/mcp"), ("/new2", "/new"), ("/model", "/model"), ("/commit", "/compact")] {
            assert!(!one_typo(typed, known), "{typed}");
        }
    }

    #[tokio::test]
    async fn settings_commands_reach_the_host_and_permissions_stay_with_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let router = SessionRouter::new(Arc::new(MockAgent::default()), state.clone());
        let chat = |id: &str| ChatTarget {
            channel_id: "lark".into(),
            account_id: "bot".into(),
            chat_id: id.into(),
            thread_id: None,
        };
        let (a, b) = (chat("a"), chat("b"));
        let say = |target: ChatTarget, text: &'static str| {
            let router = &router;
            async move {
                match router.route(&target, text, false).await.unwrap() {
                    RouteOutcome::Reply(text) => text,
                    RouteOutcome::Prompt { .. } => "PROMPT".into(),
                }
            }
        };
        assert_eq!(say(a.clone(), "/skills docx off").await, "skills|docx off|false");
        assert_eq!(say(a.clone(), "/mcp").await, "mcp||false");
        assert_eq!(say(a.clone(), "/Tools page 2").await, "tools|page 2|false");
        assert_eq!(say(a.clone(), "/mode pi").await, "mode|pi|false");
        assert!(say(a.clone(), "/modell").await.contains("/model "));
        assert_eq!(say(a.clone(), "/my-skill go").await, "PROMPT");

        let session = state.get_binding(&a.conversation_key()).await.unwrap().session_id;
        router.allow_all(&session).await;
        assert!(say(a.clone(), "/permissions nonsense").await.starts_with('❌'));
        assert!(router.allows_all(&session).await, "a refused change alters nothing");
        assert!(say(a.clone(), "/permissions ask").await.ends_with("ask"));
        assert!(!router.allows_all(&session).await);
        let shown = say(a, "/permissions").await;
        assert!(shown.lines().any(|line| line.starts_with("ask ") && line.ends_with('*')), "{shown}");
        assert!(say(b, "/permissions").await.lines().any(|line| line.starts_with("auto ") && line.ends_with('*')));
    }

    #[tokio::test]
    async fn two_wechat_accounts_are_strictly_isolated_in_list_and_switch() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        let router = SessionRouter::new(agent.clone(), state.clone());

        let alice = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot-alice".into(),
            chat_id: "user-a".into(),
            thread_id: None,
        };
        let bob = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot-bob".into(),
            chat_id: "user-b".into(),
            thread_id: None,
        };

        // Alice creates her own session
        let _ = router.route(&alice, "/new AliceSecret", false).await.unwrap();
        // Bob creates his own session
        let _ = router.route(&bob, "/new BobWork", false).await.unwrap();

        // Bob lists sessions: MUST NOT see AliceSecret
        let RouteOutcome::Reply(bob_list) = router.route(&bob, "/list", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(bob_list.contains("BobWork"));
        assert!(!bob_list.contains("AliceSecret"));

        // Bob tries to switch directly to Alice's session ID `sess-0001`: MUST BE DENIED
        let RouteOutcome::Reply(bob_switch) = router.route(&bob, "/switch sess-0001", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(bob_switch.contains("未找到会话") || bob_switch.contains("无权"));

        // Bob's binding remains his own session (`sess-0002`), never Alice's (`sess-0001`)
        assert_eq!(
            state.get_binding(&bob.conversation_key()).await.unwrap().session_id,
            "sess-0002"
        );
    }

    #[tokio::test]
    async fn new_command_displays_full_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        let router = SessionRouter::new(agent, state);

        let user = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot".into(),
            chat_id: "u1".into(),
            thread_id: None,
        };

        let RouteOutcome::Reply(reply) = router.route(&user, "/new IM Session", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(reply.contains("sess-0001"), "expected full session id in reply: {reply}");
    }

    #[tokio::test]
    async fn model_lists_effort_and_effort_command_updates_and_persists_across_switches() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        agent.models.lock().await.extend([
            ModelInfo {
                provider_id: "p1".into(),
                model_id: "deepseek-flash".into(),
                display_name: "DeepSeek:deepseek-flash".into(),
                supports_reasoning: true,
                effort: None,
            },
            ModelInfo {
                provider_id: "p2".into(),
                model_id: "gpt-6.2-astra".into(),
                display_name: "java-llm-proxy:gpt-6.2-astra".into(),
                supports_reasoning: true,
                effort: Some("high".into()),
            },
        ]);
        let router = SessionRouter::new(agent.clone(), state);
        let user = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot".into(),
            chat_id: "u1".into(),
            thread_id: None,
        };

        // `/model` shows effort inside parentheses instead of model_id
        let RouteOutcome::Reply(list) = router.route(&user, "/model", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(list.contains("1. DeepSeek:deepseek-flash (default) *"), "{list}");
        assert!(list.contains("2. java-llm-proxy:gpt-6.2-astra (high)"), "{list}");
        assert!(!list.contains("(deepseek-flash)"), "{list}");
        assert!(!list.contains("(gpt-6.2-astra)"), "{list}");

        // `/effort` with no args displays current effort and options
        let RouteOutcome::Reply(info) = router.route(&user, "/effort", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(info.contains("default"), "{info}");
        assert!(info.contains("max"), "{info}");

        // `/effort invalid` rejects unknown level
        let RouteOutcome::Reply(err) = router.route(&user, "/effort ultra", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(err.contains("ultra"), "{err}");

        // `/effort max` updates active model effort without changing other models' display
        let RouteOutcome::Reply(set_reply) = router.route(&user, "/effort MAX", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(set_reply.contains("max"), "{set_reply}");
        let RouteOutcome::Reply(list_after) = router.route(&user, "/model", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(list_after.contains("1. DeepSeek:deepseek-flash (max) *"), "{list_after}");
        assert!(list_after.contains("2. java-llm-proxy:gpt-6.2-astra (high)"), "{list_after}");

        // Switching model via `/model 2` preserves session effort (`max`)
        let RouteOutcome::Reply(sw) = router.route(&user, "/model 2", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(sw.contains("gpt-6.2-astra"), "{sw}");
        let sel = agent.selected.lock().await.get("sess-0001").cloned().unwrap();
        assert_eq!(sel.model_id, "gpt-6.2-astra");
        assert_eq!(sel.reasoning_effort.as_deref(), Some("max"));

        // `/effort default` resets reasoning_effort to None
        let RouteOutcome::Reply(reset) = router.route(&user, "/effort default", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(reset.contains("default"), "{reset}");
        let sel = agent.selected.lock().await.get("sess-0001").cloned().unwrap();
        assert_eq!(sel.reasoning_effort, None);
    }

    #[tokio::test]
    async fn every_model_is_reachable_by_page_number_and_keyword() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        let model = |provider: &str, id: String| ModelInfo {
            provider_id: provider.to_lowercase(),
            display_name: format!("{provider}:{id}"),
            model_id: id,
            supports_reasoning: true,
            effort: None,
        };
        {
            let mut models = agent.models.lock().await;
            models.extend((1..=30).map(|n| model("Go", format!("go-{n:02}"))));
            models.extend((1..=25).map(|n| model("Zen", format!("zen-{n:02}"))));
            models.push(model("Go", "shared".into()));
            models.push(model("Zen", "shared".into()));
        }
        let router = SessionRouter::new(agent.clone(), state);
        let user = ChatTarget {
            channel_id: "lark".into(),
            account_id: "bot".into(),
            chat_id: "u1".into(),
            thread_id: None,
        };
        let send = |text: &'static str| {
            let (router, user) = (&router, &user);
            async move {
                match router.route(user, text, false).await.unwrap() {
                    RouteOutcome::Reply(reply) => reply,
                    other => panic!("expected reply, got {other:?}"),
                }
            }
        };
        let selected = || async {
            let sel = agent.selected.lock().await.get("sess-0001").cloned().unwrap();
            format!("{}::{}", sel.provider_id.unwrap(), sel.model_id)
        };

        // A number works before any list was shown (e.g. after a restart).
        send("/model 31").await;
        assert_eq!(selected().await, "zen::zen-01");

        let first = send("/model").await;
        assert!(first.contains("\n20. Go:go-20 ") && !first.contains("\n21. "), "{first}");
        assert!(first.contains("1/3") && first.contains("57") && first.contains("/model page 2"), "{first}");
        let last = send("/model page 3").await;
        assert!(last.contains("\n57. Zen:shared ") && !last.contains("page 4"), "{last}");
        assert_eq!(send("/model 第3页").await, last);
        assert_eq!(send("/model page 99").await, last);

        // Search keeps catalog numbers, and its pages keep the keyword.
        let zen = send("/model zen").await;
        assert!(zen.contains("\n31. Zen:zen-01 ") && zen.contains("/model zen page 2"), "{zen}");
        assert!(!zen.contains("Go:"), "{zen}");
        assert!(send("/model zen page 2").await.contains("\n55. Zen:zen-25 "));
        send("/model 55").await;
        assert_eq!(selected().await, "zen::zen-25");

        // One match switches; the same ID at two providers asks which one.
        send("/model GO-07").await;
        assert_eq!(selected().await, "go::go-07");
        let both = send("/model shared").await;
        assert!(both.contains("56. Go:shared") && both.contains("57. Zen:shared"), "{both}");
        assert_eq!(selected().await, "go::go-07");
        send("/model zen::shared").await;
        assert_eq!(selected().await, "zen::shared");

        // Typos and bad numbers change nothing.
        for bad in ["/model no-such-model", "/model 0", "/model 58"] {
            assert!(!send(bad).await.contains('✅'), "{bad}");
        }
        assert_eq!(selected().await, "zen::shared");
    }

    #[tokio::test]
    async fn resume_lists_and_restores_local_sessions_while_enforcing_account_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        // Seed a local CLI/Desktop session (not owned by any IM account).
        agent.sessions.lock().await.push(SessionSummary {
            session_id: "cli-session-9999".into(),
            title: "Local CLI Task".into(),
            workspace_path: Some(PathBuf::from("/tmp/repo-a")),
            updated_at: Utc::now(),
            archived: false,
        });
        let router = SessionRouter::new(agent.clone(), state.clone());

        let acct_a = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot-a".into(),
            chat_id: "user-a".into(),
            thread_id: None,
        };
        let acct_b = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot-b".into(),
            chat_id: "user-b".into(),
            thread_id: None,
        };

        // Account A creates a private IM session.
        let RouteOutcome::Reply(_) = router.route(&acct_a, "/new Secret A", false).await.unwrap() else {
            panic!("expected reply");
        };

        // Account B runs `/resume` with no args: sees local CLI session, does NOT see Account A's session.
        let RouteOutcome::Reply(list_b) = router.route(&acct_b, "/resume", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(list_b.contains("Local CLI Task"), "{list_b}");
        assert!(!list_b.contains("Secret A"), "{list_b}");

        // Account B cannot resume Account A's session by exact ID.
        let RouteOutcome::Reply(denied) = router.route(&acct_b, "/resume sess-0002", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(denied.contains("⛔"), "{denied}");

        // Account B resumes the local CLI session by number from the `/resume` list.
        let RouteOutcome::Reply(resumed_idx) = router.route(&acct_b, "/resume 1", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(resumed_idx.contains("cli-session-9999"), "{resumed_idx}");

        // Account B resumes the local CLI session by ID prefix.
        let RouteOutcome::Reply(resumed) = router.route(&acct_b, "/resume cli-session", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(resumed.contains("cli-session-9999"), "{resumed}");
        assert!(resumed.contains("Local CLI Task"), "{resumed}");

        // Subsequent prompts from Account B now route to the resumed CLI session.
        let RouteOutcome::Prompt { session_id, workspace_path, .. } =
            router.route(&acct_b, "continue please", false).await.unwrap()
        else {
            panic!("expected prompt outcome");
        };
        assert_eq!(session_id, "cli-session-9999");
        assert_eq!(workspace_path, Some(PathBuf::from("/tmp/repo-a")));
    }

    #[tokio::test]
    async fn restart_command_reports_unsupported_on_non_im_run_hosts_and_validates_args() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        let router = SessionRouter::new(agent, state);
        let user = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot-a".into(),
            chat_id: "user-a".into(),
            thread_id: None,
        };

        // Invalid argument shows usage.
        let RouteOutcome::Reply(usage) = router.route(&user, "/restart --bogus", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(usage.ends_with("/restart"), "{usage}");

        // Default AgentPort implementation (Desktop/server/non-`dcl im run`) returns Unsupported.
        let RouteOutcome::Reply(unsupported) = router.route(&user, "/restart", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(unsupported.contains("dcl im run"), "{unsupported}");

        let RouteOutcome::Reply(removed) = router.route(&user, "/restart --continue", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert_eq!(removed, usage);
    }

    #[tokio::test]
    async fn projects_are_listed_by_last_use_and_switched_by_number_or_name() {
        // Not in the temporary directory: projects there are left out.
        let root = tempfile::Builder::new().prefix("projects").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = root.path().canonicalize().unwrap();
        for name in ["shop", "shop-app", "web", ".hidden"] {
            std::fs::create_dir(base.join(name)).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        for (id, path, age) in [
            ("a", base.join("web"), 3),
            ("b", base.join("shop"), 2),
            ("c", base.join("shop-app"), 1),
            ("d", base.join("shop"), 9),
            ("e", base.join("deleted"), 0),
            ("f", base.join(".hidden"), 0),
            ("g", dir.path().to_path_buf(), 0),
        ] {
            agent.sessions.lock().await.push(SessionSummary {
                session_id: id.into(),
                title: id.into(),
                workspace_path: Some(path),
                updated_at: Utc::now() - chrono::Duration::hours(age),
                archived: false,
            });
        }
        let router = SessionRouter::new(agent, state.clone());
        let user = ChatTarget {
            channel_id: "qq".into(),
            account_id: "bot-a".into(),
            chat_id: "user-a".into(),
            thread_id: None,
        };
        let ask = |text: &'static str| {
            let (router, user) = (&router, &user);
            async move {
                match router.route(user, text, false).await.unwrap() {
                    RouteOutcome::Reply(text) => text,
                    _ => panic!("expected reply"),
                }
            }
        };
        let bound = || async {
            let binding = state.get_binding(&user.conversation_key()).await.unwrap();
            folder_name(&binding.workspace_path.unwrap())
        };
        let list = ask("/projects").await;
        let names: Vec<_> = list.lines().filter(|l| l.starts_with(|c: char| c.is_ascii_digit())).collect();
        assert_eq!(names, ["1. shop-app", "2. shop", "3. web"], "{list}");
        ask("/projects 3").await;
        assert_eq!(bound().await, "web");
        assert!(ask("/workspace").await.contains("web *"));
        // An exact name wins over one that only contains it.
        ask("/projects SHOP").await;
        assert_eq!(bound().await, "shop");
        // Several matches are listed, and their numbers then count.
        let some = ask("/projects sho").await;
        assert!(some.contains("2.") && !some.contains("3."), "{some}");
        ask("/projects 2").await;
        assert!(bound().await.starts_with("shop"));
        for wrong in ["/projects 9", "/projects nothing"] {
            let before = bound().await;
            ask(wrong).await;
            assert_eq!(bound().await, before, "{wrong}");
        }
    }
}
