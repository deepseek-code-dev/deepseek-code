//! Discord Bot API v10. One outbound Gateway connection per configured bot.
mod gateway;
mod guide;
mod incoming;
mod outbound;
mod rest;
#[cfg(test)]
mod tests;
#[cfg(feature = "discord-voice")]
mod voice;

use crate::channel::{
    AuthState, ButtonMode, ChannelCapabilities, ChannelStatus, ChatTarget, DeliveryReceipt,
    ImChannel, InboundEvent, InboundMessage, OutboundMessage, StreamMode,
};
use crate::state::{AccountRecord, ImStateStore};
use crate::{ImError, ImResult};
use async_trait::async_trait;
use chrono::Utc;
use futures::{stream::FuturesUnordered, StreamExt};
use reqwest::Method;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, RwLock};
use tokio_util::sync::CancellationToken;

const MAX_TEXT: usize = 2000;
const MAX_FILE: u64 = 10 * 1024 * 1024;
const GATEWAY: &str = "wss://gateway.discord.gg";

fn snowflake(s: &str) -> bool {
    !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u64>().is_ok()
}

pub struct DiscordChannel {
    state: Arc<ImStateStore>,
    api: rest::Api,
    gateway: String,
    states: RwLock<HashMap<String, AuthState>>,
    #[cfg(feature = "discord-voice")]
    voice: Arc<voice::Voice>,
}

impl DiscordChannel {
    pub fn new(state: Arc<ImStateStore>) -> ImResult<Self> {
        Ok(Self {
            state,
            api: rest::Api::new()?,
            gateway: GATEWAY.into(),
            states: RwLock::default(),
            #[cfg(feature = "discord-voice")]
            voice: Arc::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn local(state: Arc<ImStateStore>, base: &str) -> Self {
        let mut channel = Self::new(state).unwrap();
        channel.api.base = base.into();
        channel
    }

    #[cfg(test)]
    pub(crate) fn message(bot: &str, data: &serde_json::Value) -> Option<InboundEvent> {
        incoming::Threads::default().message(bot, data)
    }

    pub async fn login(&self, token: &str, name: Option<&str>) -> ImResult<()> {
        let token = token.trim();
        let user = self
            .api
            .request(Method::GET, "/users/@me", Some(token), |r| r)
            .await?;
        let id = user["id"].as_str().filter(|s| snowflake(s));
        let username = user["username"].as_str().filter(|s| {
            !s.trim().is_empty() && !s.chars().any(char::is_control) && !s.contains(token)
        });
        let (Some(id), Some(username), true) = (id, username, user["bot"] == true) else {
            return Err(ImError::AuthRequired(
                "Discord did not return a bot identity".into(),
            ));
        };
        let display = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(username);
        self.state
            .save_account(AccountRecord {
                channel_id: self.id().into(),
                account_id: id.into(),
                display_name: Some(display.into()),
                data: json!({"bot_token":token,"bot_name":username}),
                updated_at: Utc::now(),
            })
            .await
    }

    async fn token(&self, target: &ChatTarget) -> ImResult<String> {
        self.state
            .get_account(self.id(), &target.account_id)
            .await
            .and_then(|account| account.data["bot_token"].as_str().map(str::to_owned))
            .ok_or_else(|| ImError::AccountNotFound("Discord bot not configured".into()))
    }
}

#[async_trait]
impl ImChannel for DiscordChannel {
    fn id(&self) -> &'static str {
        "discord"
    }
    fn display_name(&self) -> &'static str {
        "Discord"
    }

    #[cfg(feature = "discord-voice")]
    fn calls(&self) -> Option<Arc<dyn crate::calls::CallAccess>> {
        Some(self.voice.clone())
    }

    fn guide(&self, msg: &InboundMessage) -> Option<String> {
        guide::asks_to_be_added(&msg.text).then(|| guide::how_to_add(&msg.target.account_id))
    }

    async fn open_thread(&self, msg: &InboundMessage, name: &str) -> ImResult<ChatTarget> {
        let channel = &msg.target.chat_id;
        if msg.target.thread_id.is_some() || !snowflake(channel) || !snowflake(&msg.message_id) {
            return Err(ImError::Unsupported);
        }
        let token = self.token(&msg.target).await?;
        let path = format!("/channels/{channel}/messages/{}/threads", msg.message_id);
        let body = json!({"name":name,"auto_archive_duration":1440});
        let thread = self
            .api
            .request(Method::POST, &path, Some(&token), |r| r.json(&body))
            .await?;
        let id = thread["id"]
            .as_str()
            .filter(|s| snowflake(s))
            .ok_or_else(|| ImError::Protocol("Discord did not return a thread".into()))?;
        let target = ChatTarget {
            thread_id: Some(id.into()),
            ..msg.target.clone()
        };
        // The Gateway may name the new thread only after the call needs it.
        #[cfg(feature = "discord-voice")]
        self.voice.add_thread(&target);
        Ok(target)
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            stream_mode: StreamMode::EditInPlace,
            buttons: ButtonMode::NativeCallback,
            supports_typing: true,
            supports_media_send: true,
            supports_quote: true,
            max_text_chars: MAX_TEXT,
            max_file_bytes: MAX_FILE,
            ..Default::default()
        }
    }

    fn format_stream_reply(&self, text: &str, limit: usize) -> Option<Vec<OutboundMessage>> {
        Some(
            outbound::split(text, limit)
                .into_iter()
                .map(OutboundMessage::text)
                .collect(),
        )
    }

    async fn status(&self) -> ChannelStatus {
        let accounts = self.state.list_channel_accounts(self.id()).await;
        let states = self.states.read().await;
        let active = accounts
            .iter()
            .find(|a| matches!(states.get(&a.account_id), Some(AuthState::Connected { .. })))
            .or_else(|| accounts.first());
        let state = active
            .and_then(|a| states.get(&a.account_id))
            .cloned()
            .unwrap_or(AuthState::Disconnected { reason: None });
        ChannelStatus {
            channel_id: self.id().into(),
            display_name: self.display_name().into(),
            connected: matches!(state, AuthState::Connected { .. }),
            state,
            capabilities: self.capabilities(),
            active_account_id: active.map(|a| a.account_id.clone()),
        }
    }

    async fn start(
        &self,
        tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) -> ImResult<()> {
        // Own the futures here: stopping a monitor also drops any in-flight handshake or retry.
        let mut workers = FuturesUnordered::new();
        let mut active: HashMap<String, (String, CancellationToken)> = HashMap::new();
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                _ = tx.closed() => break,
                _ = workers.next(), if !workers.is_empty() => continue,
                _ = tick.tick() => {}
            }
            self.state.sync_accounts_from_disk().await?;
            let accounts = self.state.list_channel_accounts(self.id()).await;
            active.retain(|id, (token, stop)| {
                let keep = accounts.iter().any(|a| {
                    a.account_id == *id && a.data["bot_token"].as_str() == Some(token.as_str())
                });
                if !keep {
                    stop.cancel();
                }
                keep
            });
            self.states
                .write()
                .await
                .retain(|id, _| active.contains_key(id));
            for account in accounts {
                if active.contains_key(&account.account_id) {
                    continue;
                }
                let Some(token) = account.data["bot_token"].as_str() else {
                    continue;
                };
                let stop = cancel.child_token();
                active.insert(account.account_id.clone(), (token.into(), stop.clone()));
                workers.push(self.monitor(account, tx.clone(), stop));
            }
        }
        self.states.write().await.clear();
        Ok(())
    }

    async fn send(&self, target: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
        self.post(target, &msg, None).await
    }

    fn new_delivery_nonce(&self) -> Option<String> {
        Some(uuid::Uuid::new_v4().simple().to_string()[..24].to_owned())
    }

    async fn edit(
        &self,
        target: &ChatTarget,
        receipt: &DeliveryReceipt,
        msg: OutboundMessage,
    ) -> ImResult<()> {
        self.post(target, &msg, Some(&receipt.message_id))
            .await
            .map(|_| ())
    }

    async fn set_typing(&self, target: &ChatTarget, active: bool) -> ImResult<()> {
        if active {
            let path = format!("/channels/{}/typing", outbound::destination(target)?);
            let token = self.token(target).await?;
            self.api
                .request(Method::POST, &path, Some(&token), |r| r)
                .await?;
        }
        Ok(())
    }

    async fn disconnect(&self) -> ImResult<()> {
        self.state
            .update(|s| s.accounts.retain(|_, a| a.channel_id != self.id()))
            .await?;
        self.states.write().await.clear();
        Ok(())
    }
}
