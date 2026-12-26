//! Built-in Telegram Bot API [`ImChannel`] implementation.
//!
//! Features:
//! - Multi-account hot-reloading long-polling (`getUpdates`, 30s timeout, persisted offset)
//! - Native inline keyboard approval buttons (`callback_query` + `answerCallbackQuery`)
//! - In-place streaming edits (`StreamMode::EditInPlace` via `editMessageText`)
//! - Typing indicator (`sendChatAction`)
//! - Native multipart media and document uploads with optional captions

mod incoming;
mod outbound;

#[cfg(test)]
mod tests;

use crate::channel::{
    AuthState, ButtonMode, CardActionEvent, ChannelCapabilities, ChannelStatus, ChatTarget,
    DeliveryReceipt, ImChannel, InboundEvent, OutboundMessage, StreamMode,
};
use crate::state::ImStateStore;
use crate::{ImError, ImResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, RwLock};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramAccount {
    pub account_id: String,
    pub bot_token: String,
    #[serde(default)]
    pub bot_username: Option<String>,
}

pub struct TelegramChannel {
    client: reqwest::Client,
    state: Arc<ImStateStore>,
    auth_state: RwLock<AuthState>,
}

impl TelegramChannel {
    pub fn new(state: Arc<ImStateStore>) -> ImResult<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ImError::Transport(format!("reqwest build failed: {e}")))?;
        Ok(Self {
            client,
            state,
            auth_state: RwLock::new(AuthState::Disconnected { reason: None }),
        })
    }

    async fn load_all_accounts(&self) -> Vec<TelegramAccount> {
        self.state
            .list_channel_accounts("telegram")
            .await
            .into_iter()
            .filter_map(|r| serde_json::from_value::<TelegramAccount>(r.data).ok())
            .collect()
    }

    async fn load_account(&self, account_id: &str) -> ImResult<TelegramAccount> {
        let rec = self
            .state
            .get_account("telegram", account_id)
            .await
            .ok_or_else(|| {
                ImError::AccountNotFound(format!("telegram account '{account_id}' not found"))
            })?;
        serde_json::from_value::<TelegramAccount>(rec.data)
            .map_err(|e| ImError::Protocol(format!("corrupt telegram account: {e}")))
    }

    fn api_url(token: &str, method: &str) -> String {
        format!("https://api.telegram.org/bot{token}/{method}")
    }

    async fn poll_bot_loop(
        client: reqwest::Client,
        state: Arc<ImStateStore>,
        account: TelegramAccount,
        tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) {
        // Drain albums even during a long poll, callback acknowledgement or retry delay.
        let window = state.read(|s| s.settings.attachment_merge_window_ms).await;
        let window = Duration::from_millis(window.clamp(100, 30_000));
        let (parts, rx) = mpsc::channel(32);
        tokio::select! {
            _ = cancel.cancelled() => (),
            _ = tx.closed() => (),
            _ = incoming::collect_albums(rx, &tx, window) => (),
            _ = Self::poll_updates(client, state, account, &tx, parts) => (),
        }
    }

    async fn poll_updates(
        client: reqwest::Client,
        state: Arc<ImStateStore>,
        account: TelegramAccount,
        tx: &mpsc::Sender<InboundEvent>,
        parts: mpsc::Sender<incoming::Part>,
    ) {
        let mut offset: i64 = state
            .get_cursor("telegram", &account.account_id)
            .await
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);

        loop {
            let url = Self::api_url(&account.bot_token, "getUpdates");
            let req = client
                .post(&url)
                .timeout(Duration::from_secs(38))
                .json(&json!({
                    "offset": offset,
                    "timeout": 30,
                    "allowed_updates": ["message", "callback_query"],
                }))
                .send();

            let Ok(res) = req.await else {
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            };

            let Ok(body) = res.json::<Value>().await else {
                continue;
            };
            if !body["ok"].as_bool().unwrap_or(false) {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }

            let Some(updates) = body["result"].as_array() else {
                continue;
            };
            for upd in updates {
                if let Some(uid) = upd["update_id"].as_i64() {
                    offset = uid + 1;
                    let _ = state
                        .set_cursor("telegram", &account.account_id, offset.to_string())
                        .await;
                }

                if let Some(cb) = upd.get("callback_query") {
                    let cb_id = cb["id"].as_str().unwrap_or("");
                    let data = cb["data"].as_str().unwrap_or("").to_string();
                    let chat_id = cb
                        .pointer("/message/chat/id")
                        .and_then(|v| v.as_i64())
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    let sender_id = cb
                        .pointer("/from/id")
                        .and_then(|v| v.as_i64())
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    let msg_id = cb
                        .pointer("/message/message_id")
                        .and_then(|v| v.as_i64())
                        .map(|n| n.to_string());

                    if !cb_id.is_empty() {
                        let _ = client
                            .post(Self::api_url(&account.bot_token, "answerCallbackQuery"))
                            .json(&json!({ "callback_query_id": cb_id }))
                            .send()
                            .await;
                    }
                    if !chat_id.is_empty() && !data.is_empty() {
                        let _ = tx
                            .send(InboundEvent::CardAction(CardActionEvent {
                                action_id: cb_id.to_string(),
                                target: ChatTarget {
                                    channel_id: "telegram".into(),
                                    account_id: account.account_id.clone(),
                                    chat_id,
                                    thread_id: None,
                                },
                                sender_id,
                                callback_data: data,
                                message_id: msg_id,
                            }))
                            .await;
                    }
                    continue;
                }

                if let Some(m) = upd.get("message") {
                    incoming::dispatch(&account, m, tx, &parts).await;
                }
            }
        }
    }
}

#[async_trait]
impl ImChannel for TelegramChannel {
    fn id(&self) -> &'static str {
        "telegram"
    }

    fn display_name(&self) -> &'static str {
        "Telegram"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            stream_mode: StreamMode::EditInPlace,
            buttons: ButtonMode::NativeCallback,
            supports_typing: true,
            supports_media_send: true,
            supports_quote: true,
            supports_qr_login: false,
            max_text_chars: 4_096,
            max_file_bytes: outbound::MAX_FILE_BYTES,
            reply_window_quota: None,
        }
    }

    async fn status(&self) -> ChannelStatus {
        let accounts = self.state.list_channel_accounts("telegram").await;
        let state = self.auth_state.read().await.clone();
        ChannelStatus {
            channel_id: "telegram".into(),
            display_name: "Telegram".into(),
            connected: matches!(state, AuthState::Connected { .. }),
            state,
            capabilities: self.capabilities(),
            active_account_id: accounts.first().map(|a| a.account_id.clone()),
        }
    }

    async fn start(
        &self,
        tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) -> ImResult<()> {
        let mut active: HashMap<String, (String, CancellationToken)> = HashMap::new();
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        let _ = self.state.sync_accounts_from_disk().await;

        loop {
            let accounts = self.load_all_accounts().await;
            let current_ids: std::collections::HashSet<String> =
                accounts.iter().map(|a| a.account_id.clone()).collect();

            let removed: Vec<String> = active
                .keys()
                .filter(|id| !current_ids.contains(*id))
                .cloned()
                .collect();
            for id in removed {
                if let Some((_, c)) = active.remove(&id) {
                    c.cancel();
                }
            }

            let mut spawned_any = false;
            for acc in &accounts {
                let needs = match active.get(&acc.account_id) {
                    None => true,
                    Some((tok, c)) => tok != &acc.bot_token || c.is_cancelled(),
                };
                if needs {
                    if let Some((_, old)) = active.remove(&acc.account_id) {
                        old.cancel();
                    }
                    let child = cancel.child_token();
                    active.insert(
                        acc.account_id.clone(),
                        (acc.bot_token.clone(), child.clone()),
                    );
                    println!(
                        "[IM Telegram] Polling active for account_id={}",
                        acc.account_id
                    );
                    tokio::spawn(Self::poll_bot_loop(
                        self.client.clone(),
                        self.state.clone(),
                        acc.clone(),
                        tx.clone(),
                        child,
                    ));
                    spawned_any = true;
                }
            }

            if spawned_any && !accounts.is_empty() {
                let connected = AuthState::Connected {
                    account_id: accounts[0].account_id.clone(),
                    display_name: accounts[0].bot_username.clone(),
                };
                *self.auth_state.write().await = connected.clone();
                let _ = tx
                    .send(InboundEvent::AuthStateChanged {
                        channel_id: "telegram".into(),
                        state: connected,
                    })
                    .await;
            }

            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tick.tick() => {
                    let _ = self.state.sync_accounts_from_disk().await;
                }
            }
        }

        for (_, (_, c)) in active.drain() {
            c.cancel();
        }
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }

    async fn send(&self, target: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
        let account = self.load_account(&target.account_id).await?;
        let base = Self::api_url(&account.bot_token, "");
        outbound::send(&self.client, &base, target, msg).await
    }

    async fn edit(
        &self,
        target: &ChatTarget,
        receipt: &DeliveryReceipt,
        msg: OutboundMessage,
    ) -> ImResult<()> {
        let account = self.load_account(&target.account_id).await?;
        let Ok(mid) = receipt.message_id.parse::<i64>() else {
            return Ok(());
        };
        let _ = self
            .client
            .post(Self::api_url(&account.bot_token, "editMessageText"))
            .timeout(Duration::from_secs(10))
            .json(&json!({
                "chat_id": target.chat_id,
                "message_id": mid,
                "text": msg.text,
            }))
            .send()
            .await;
        Ok(())
    }

    async fn set_typing(&self, target: &ChatTarget, active: bool) -> ImResult<()> {
        if !active {
            return Ok(());
        }
        let Ok(account) = self.load_account(&target.account_id).await else {
            return Ok(());
        };
        let _ = self
            .client
            .post(Self::api_url(&account.bot_token, "sendChatAction"))
            .timeout(Duration::from_secs(5))
            .json(&json!({
                "chat_id": target.chat_id,
                "action": "typing",
            }))
            .send()
            .await;
        Ok(())
    }

    async fn disconnect(&self) -> ImResult<()> {
        for acc in self.state.list_channel_accounts("telegram").await {
            let _ = self.state.remove_account("telegram", &acc.account_id).await;
        }
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }
}
