//! HuLa bots use a separate bearer credential, never a user's IM login token.
use crate::channel::{
    AuthState, ChannelCapabilities, ChannelStatus, ChatTarget, DeliveryReceipt, ImChannel,
    InboundEvent, InboundMessage, OutboundMessage,
};
use crate::state::{AccountRecord, ImStateStore};
use crate::{ImError, ImResult};
use async_trait::async_trait;
use chrono::Utc;
use futures::future::join_all;
use reqwest::{Client, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, RwLock};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod tests;

const ID: &str = "hula";
// im_message.content is VARCHAR(1024) in the HuLa schema.
const LIMIT: usize = 1024;

#[derive(Serialize, Deserialize)]
struct Account {
    origin: String,
    token: String,
    owner: String,
    room: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    bot_id: String,
    owner_id: String,
    room_id: String,
    name: String,
    latest_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    next_id: String,
    updates: Vec<Update>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Update {
    message_id: String,
    room_id: String,
    sender_id: String,
    text: String,
    group: bool,
    mentioned: bool,
    reply_to: Option<String>,
}

fn protocol() -> ImError {
    ImError::Protocol("Invalid HuLa bot response".into())
}

fn positive(id: &str) -> bool {
    id.parse::<i64>()
        .is_ok_and(|n| n > 0 && n.to_string() == id)
}

fn origin(server: &str) -> ImResult<String> {
    let invalid =
        || ImError::Protocol("Expected an HTTPS server origin (HTTP only on loopback)".into());
    let url = Url::parse(server.trim()).map_err(|_| invalid())?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(url.scheme() == "https" || (local && url.scheme() == "http"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url.origin().ascii_serialization())
}

pub struct HulaChannel {
    state: Arc<ImStateStore>,
    client: Client,
    auth: RwLock<AuthState>,
}

impl HulaChannel {
    pub fn new(state: Arc<ImStateStore>) -> ImResult<Self> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(12))
            .build()
            .map_err(|_| ImError::Transport("HuLa HTTP client failed".into()))?;
        Ok(Self {
            state,
            client,
            auth: RwLock::new(AuthState::Disconnected { reason: None }),
        })
    }

    async fn post<T: DeserializeOwned>(
        &self,
        server: &str,
        token: &str,
        method: &str,
        body: Value,
    ) -> ImResult<T> {
        let url = format!("{}/api/im/anyUser/bot/{method}", origin(server)?);
        let res = self
            .client
            .post(url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|_| ImError::Transport(format!("HuLa {method} request failed")))?;
        let status = res.status();
        let expired = || ImError::AuthRequired("Check the HuLa bot token and log in again".into());
        if status.as_u16() == 401 {
            return Err(expired());
        }
        if !status.is_success() {
            return Err(ImError::Transport(format!(
                "HuLa {method}: HTTP {}",
                status.as_u16()
            )));
        }
        let mut envelope: Value = res.json().await.map_err(|_| protocol())?;
        if envelope["code"] == 401 {
            return Err(expired());
        }
        if envelope["code"] != 200 || envelope["success"] != true {
            return Err(ImError::Protocol(format!(
                "HuLa {method} refused (code {:?})",
                envelope["code"].as_i64()
            )));
        }
        serde_json::from_value(envelope["data"].take()).map_err(|_| protocol())
    }

    pub async fn login(&self, server: &str, token: &str, alias: Option<&str>) -> ImResult<()> {
        let origin = origin(server)?;
        let me: Identity = self.post(&origin, token, "getMe", json!({})).await?;
        if !positive(&me.bot_id)
            || !positive(&me.owner_id)
            || !positive(&me.room_id)
            || me.owner_id == me.bot_id
            || !(me.latest_id == "0" || positive(&me.latest_id))
        {
            return Err(protocol());
        }
        // Different self-hosted servers can issue the same numeric bot id.
        let key = ImStateStore::account_key(ID, &me.bot_id);
        let data = serde_json::to_value(Account {
            origin,
            token: token.into(),
            owner: me.owner_id,
            room: me.room_id,
        })
        .map_err(|_| protocol())?;
        let record = AccountRecord {
            channel_id: ID.into(),
            account_id: me.bot_id,
            display_name: Some(
                alias
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .unwrap_or(&me.name)
                    .into(),
            ),
            data,
            updated_at: Utc::now(),
        };
        self.state
            .update(|s| {
                if let Some(previous) = s.accounts.get(&key) {
                    if previous.data["origin"] != record.data["origin"]
                        || previous.data["owner"] != record.data["owner"]
                    {
                        return Err(ImError::Protocol(
                            "HuLa account ID already bound to a different server or owner".into(),
                        ));
                    }
                } else {
                    // Never execute messages from before the user connected this bot.
                    s.cursors.insert(key.clone(), me.latest_id);
                }
                s.accounts.insert(key, record);
                Ok(())
            })
            .await?
    }

    async fn poll(&self, record: &AccountRecord, tx: &mpsc::Sender<InboundEvent>) -> ImResult<()> {
        let account: Account =
            serde_json::from_value(record.data.clone()).map_err(|_| protocol())?;
        let id = &record.account_id;
        let cursor = self.state.get_cursor(ID, id).await.ok_or_else(protocol)?;
        let page: Page = self
            .post(
                &account.origin,
                &account.token,
                "getUpdates",
                json!({"afterId":cursor}),
            )
            .await?;
        let mut previous = cursor.parse::<i64>().map_err(|_| protocol())?;
        let next = page.next_id.parse::<i64>().map_err(|_| protocol())?;
        if next < previous {
            return Err(protocol());
        }
        self.state.sync_accounts_from_disk().await?;
        if self
            .state
            .get_account(ID, id)
            .await
            .is_none_or(|a| a.updated_at != record.updated_at)
        {
            return Ok(());
        }
        for update in page.updates {
            let n = update.message_id.parse::<i64>().map_err(|_| protocol())?;
            if n <= previous || n > next || !positive(&update.room_id) {
                return Err(protocol());
            }
            previous = n;
            // The channel can run local tools. Never let another group member or bot drive it.
            if update.sender_id != account.owner
                || update.text.trim().is_empty()
                || (update.group && !update.mentioned)
                || (!update.group && update.room_id != account.room)
            {
                continue;
            }
            let msg = InboundMessage {
                message_id: format!("{id}:{}", update.message_id),
                target: ChatTarget {
                    channel_id: ID.into(),
                    account_id: id.clone(),
                    chat_id: update.room_id,
                    thread_id: None,
                },
                sender_id: update.sender_id,
                sender_name: None,
                text: update.text,
                attachments: vec![],
                quote_message_id: update.reply_to,
                quote_text: None,
                timestamp: Utc::now(),
                is_group: update.group,
                mentioned_bot: update.mentioned,
            };
            tx.send(InboundEvent::Message(msg))
                .await
                .map_err(|_| ImError::Transport("HuLa receiver closed".into()))?;
        }
        if page.next_id != cursor {
            self.state.set_cursor(ID, id, page.next_id).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl ImChannel for HulaChannel {
    fn id(&self) -> &'static str {
        ID
    }
    fn display_name(&self) -> &'static str {
        "HuLa"
    }
    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            supports_quote: true,
            max_text_chars: LIMIT,
            ..Default::default()
        }
    }
    async fn status(&self) -> ChannelStatus {
        let state = self.auth.read().await.clone();
        ChannelStatus {
            channel_id: ID.into(),
            display_name: self.display_name().into(),
            connected: matches!(state, AuthState::Connected { .. }),
            state,
            capabilities: self.capabilities(),
            active_account_id: self
                .state
                .list_channel_accounts(ID)
                .await
                .first()
                .map(|r| r.account_id.clone()),
        }
    }

    async fn start(
        &self,
        tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) -> ImResult<()> {
        let listen = async {
            loop {
                self.state.sync_accounts_from_disk().await?;
                let accounts = self.state.list_channel_accounts(ID).await;
                let results = join_all(accounts.iter().map(|a| self.poll(a, &tx))).await;
                let state = if let Some(i) = results.iter().position(Result::is_ok) {
                    AuthState::Connected {
                        account_id: accounts[i].account_id.clone(),
                        display_name: accounts[i].display_name.clone(),
                    }
                } else if let Some(Err(e)) = results.first() {
                    AuthState::Error {
                        message: e.to_string(),
                    }
                } else {
                    AuthState::Disconnected { reason: None }
                };
                let delay = if matches!(state, AuthState::Error { .. }) {
                    8
                } else {
                    2
                };
                if *self.auth.read().await != state {
                    *self.auth.write().await = state.clone();
                    if tx
                        .send(InboundEvent::AuthStateChanged {
                            channel_id: ID.into(),
                            state,
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_secs(delay)).await;
            }
            Ok(())
        };
        let result = tokio::select! { _ = cancel.cancelled() => Ok(()), _ = tx.closed() => Ok(()), r = listen => r };
        *self.auth.write().await = AuthState::Disconnected { reason: None };
        result
    }

    async fn send(&self, target: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
        if target.channel_id != ID
            || target.thread_id.is_some()
            || !msg.attachments.is_empty()
            || !msg.buttons.is_empty()
        {
            return Err(ImError::Unsupported);
        }
        if !positive(&target.chat_id) || msg.text.trim().is_empty() {
            return Err(ImError::Protocol(
                "Invalid HuLa destination or text length".into(),
            ));
        }
        if msg.proactive && msg.text.chars().count() > LIMIT {
            return Err(ImError::Protocol(
                "HuLa notifications are limited to 1024 characters".into(),
            ));
        }
        let record = self
            .state
            .get_account(ID, &target.account_id)
            .await
            .ok_or_else(|| ImError::AccountNotFound("HuLa bot not configured".into()))?;
        let account: Account = serde_json::from_value(record.data).map_err(|_| protocol())?;
        // The hub chunks model replies, but command output (e.g. /help) can be longer.
        let mut chars = msg.text.chars();
        let mut receipt = None;
        while !chars.as_str().is_empty() {
            let text: String = chars.by_ref().take(LIMIT).collect();
            if text.trim().is_empty() {
                continue;
            }
            let data: Value = self
                .post(
                    &account.origin,
                    &account.token,
                    "sendMessage",
                    json!({"roomId": target.chat_id, "text": text, "replyTo": msg.reply_to_message_id}),
                )
                .await?;
            let message_id = data["messageId"]
                .as_str()
                .filter(|s| positive(s))
                .ok_or_else(protocol)?;
            receipt = Some(DeliveryReceipt {
                message_id: message_id.into(),
                sent_at: Utc::now(),
            });
        }
        receipt.ok_or_else(protocol)
    }

    async fn disconnect(&self) -> ImResult<()> {
        for record in self.state.list_channel_accounts(ID).await {
            self.state.remove_account(ID, &record.account_id).await?;
        }
        Ok(())
    }
}
