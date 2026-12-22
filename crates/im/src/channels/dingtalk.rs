//! Built-in DingTalk (`api.dingtalk.com`) [`ImChannel`] implementation.
//!
//! Supports both DingTalk Open API app credentials (`app_key` + `app_secret` + `robot_code`)
//! and custom robot webhook URLs. Open API targets are staff userIds or
//! `group:<openConversationId>`; a webhook always posts to its fixed group.

mod upload;

#[cfg(test)]
mod tests;

use crate::channel::{
    AuthState, ButtonMode, ChannelCapabilities, ChannelStatus, ChatTarget, DeliveryReceipt,
    ImChannel, InboundEvent, InboundMessage, OutboundMessage, StreamMode,
};
use crate::state::ImStateStore;
use crate::{ImError, ImResult};
use async_trait::async_trait;
use chrono::Utc;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DingTalkAccount {
    pub app_key: String,
    pub app_secret: String,
    #[serde(default)]
    pub robot_code: Option<String>,
    #[serde(default)]
    pub webhook_url: Option<String>,
}

struct CachedToken {
    token: String,
    expires_at: Instant,
}

struct Template {
    key: &'static str,
    params: Value,
}

impl Template {
    fn markdown(text: &str) -> Self {
        Self {
            key: "sampleMarkdown",
            params: json!({"title": "DeepSeek Code", "text": text}),
        }
    }
}

// Never include a request URL (upload tokens and webhook secrets), a raw
// response, or the list of employee IDs in tool output.
async fn request(action: &str, req: reqwest::RequestBuilder) -> ImResult<Value> {
    let response = req.send().await.map_err(|e| {
        ImError::Transport(format!("dingtalk {action} failed: {}", e.without_url()))
    })?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| ImError::Protocol(format!("dingtalk {action} HTTP {status}: invalid JSON")))?;
    check_response(action, status, &body)?;
    Ok(body)
}

fn check_response(action: &str, status: StatusCode, body: &Value) -> ImResult<()> {
    // The legacy upload and webhook APIs signal errors even on HTTP 200.
    let legacy = matches!(action, "upload" | "webhook");
    let errcode = body["errcode"].as_i64();
    if !status.is_success()
        || (legacy && errcode != Some(0))
        || errcode.is_some_and(|n| n != 0)
        || !body["code"].is_null()
    {
        let code = body["code"]
            .as_str()
            .filter(|s| {
                s.len() <= 96
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            })
            .map(str::to_owned)
            .or_else(|| errcode.map(|n| n.to_string()))
            .unwrap_or_else(|| "unknown".into());
        let reason = format!("dingtalk {action} refused (HTTP {status}, code={code})");
        return Err(if action == "token" {
            ImError::AuthRequired(reason)
        } else {
            ImError::Protocol(reason)
        });
    }
    Ok(())
}

fn message_id(body: &Value) -> ImResult<String> {
    // Each batch has exactly one recipient. A query key can also be present
    // when that recipient was rejected.
    for field in [
        "invalidStaffIdList",
        "flowControlledStaffIdList",
        "filteredStaffIdList",
    ] {
        if !body[field].is_null() && !body[field].as_array().is_some_and(Vec::is_empty) {
            return Err(ImError::Protocol(format!(
                "dingtalk rejected the recipient ({field})"
            )));
        }
    }
    body["processQueryKey"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ImError::Protocol("dingtalk send missing processQueryKey".into()))
}

fn destination(chat_id: &str) -> ImResult<(&'static str, Value)> {
    let (group, id) = match chat_id.strip_prefix("group:") {
        Some(id) => (true, id),
        None => (false, chat_id.strip_prefix("user:").unwrap_or(chat_id)),
    };
    if id.trim().is_empty() || id.contains(':') {
        return Err(ImError::Protocol("invalid dingtalk chat_id".into()));
    }
    Ok(if group {
        ("groupMessages/send", json!({"openConversationId": id}))
    } else {
        ("oToMessages/batchSend", json!({"userIds": [id]}))
    })
}

pub struct DingTalkChannel {
    client: reqwest::Client,
    state: Arc<ImStateStore>,
    tokens: Mutex<HashMap<String, CachedToken>>,
    auth_state: RwLock<AuthState>,
}

impl DingTalkChannel {
    pub fn new(state: Arc<ImStateStore>) -> ImResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ImError::Transport(format!("reqwest build failed: {e}")))?;
        Ok(Self {
            client,
            state,
            tokens: Mutex::new(HashMap::new()),
            auth_state: RwLock::new(AuthState::Disconnected { reason: None }),
        })
    }

    async fn load_account(&self, account_id: &str) -> ImResult<DingTalkAccount> {
        let rec = self
            .state
            .get_account("dingtalk", account_id)
            .await
            .ok_or_else(|| {
                ImError::AccountNotFound(format!("dingtalk account '{account_id}' not found"))
            })?;
        serde_json::from_value::<DingTalkAccount>(rec.data)
            .map_err(|e| ImError::Protocol(format!("corrupt dingtalk account: {e}")))
    }

    async fn access_token(&self, account: &DingTalkAccount) -> ImResult<String> {
        if let Some(cached) = self.tokens.lock().await.get(&account.app_key) {
            if Instant::now() < cached.expires_at {
                return Ok(cached.token.clone());
            }
        }
        let req = self
            .client
            .post("https://api.dingtalk.com/v1.0/oauth2/accessToken")
            .json(&json!({
                "appKey": account.app_key,
                "appSecret": account.app_secret,
            }));
        let resp = request("token", req).await?;

        let token = resp["accessToken"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ImError::AuthRequired("dingtalk missing accessToken".into()))?
            .to_string();
        let expire_secs = resp["expireIn"]
            .as_u64()
            .unwrap_or(7200)
            .saturating_sub(120);
        self.tokens.lock().await.insert(
            account.app_key.clone(),
            CachedToken {
                token: token.clone(),
                expires_at: Instant::now() + Duration::from_secs(expire_secs),
            },
        );
        Ok(token)
    }

    async fn post_message(
        &self,
        token: &str,
        robot_code: &str,
        destination: &(&str, Value),
        message: Template,
    ) -> ImResult<DeliveryReceipt> {
        let (endpoint, recipient) = destination;
        let mut body = recipient.clone();
        body["robotCode"] = json!(robot_code);
        body["msgKey"] = json!(message.key);
        body["msgParam"] = Value::String(message.params.to_string());
        let req = self
            .client
            .post(format!("https://api.dingtalk.com/v1.0/robot/{endpoint}"))
            .header("x-acs-dingtalk-access-token", token)
            .json(&body);
        let resp = request("send", req).await?;
        Ok(DeliveryReceipt {
            message_id: message_id(&resp)?,
            sent_at: Utc::now(),
        })
    }

    /// Parse a DingTalk robot webhook callback into a normalized [`InboundMessage`].
    pub fn parse_webhook_event(&self, account_id: &str, payload: &Value) -> Option<InboundMessage> {
        let text = payload
            .pointer("/text/content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            return None;
        }
        // A private conversationId is not the employee userId required for replies.
        let is_group = payload["conversationType"] == "2" || payload["conversationType"] == 2;
        let chat_id = if is_group {
            format!("group:{}", payload["conversationId"].as_str()?)
        } else {
            let staff = payload["senderStaffId"].as_str()?;
            if staff.contains(':') {
                return None;
            }
            staff.to_string()
        };
        destination(&chat_id).ok()?;
        let sender_id = payload
            .get("senderStaffId")
            .or_else(|| payload.get("senderId"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        Some(InboundMessage {
            message_id: payload
                .get("msgId")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            target: ChatTarget {
                channel_id: "dingtalk".into(),
                account_id: account_id.to_string(),
                chat_id,
                thread_id: None,
            },
            sender_id,
            sender_name: payload
                .get("senderNick")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            text,
            attachments: vec![],
            quote_message_id: None,
            quote_text: None,
            timestamp: Utc::now(),
            is_group,
            mentioned_bot: true,
        })
    }
}

#[async_trait]
impl ImChannel for DingTalkChannel {
    fn id(&self) -> &'static str {
        "dingtalk"
    }

    fn display_name(&self) -> &'static str {
        "钉钉 (DingTalk)"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            stream_mode: StreamMode::None,
            buttons: ButtonMode::None,
            supports_typing: false,
            supports_media_send: true,
            supports_quote: false,
            supports_qr_login: false,
            max_text_chars: 15_000,
            max_file_bytes: upload::MAX_FILE_BYTES,
            reply_window_quota: None,
        }
    }

    async fn status(&self) -> ChannelStatus {
        let accounts = self.state.list_channel_accounts("dingtalk").await;
        let state = self.auth_state.read().await.clone();
        ChannelStatus {
            channel_id: "dingtalk".into(),
            display_name: self.display_name().into(),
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
        let accounts = self.state.list_channel_accounts("dingtalk").await;
        let Some(first) = accounts.first() else {
            return Err(ImError::AccountNotFound(
                "no dingtalk account configured".into(),
            ));
        };
        let acc = self.load_account(&first.account_id).await?;
        if !acc.app_key.is_empty() && !acc.app_secret.is_empty() {
            let _ = self.access_token(&acc).await?;
        }
        let connected = AuthState::Connected {
            account_id: acc.app_key.clone(),
            display_name: Some("DingTalk".into()),
        };
        *self.auth_state.write().await = connected.clone();
        let _ = tx
            .send(InboundEvent::AuthStateChanged {
                channel_id: "dingtalk".into(),
                state: connected,
            })
            .await;

        cancel.cancelled().await;
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }

    async fn send(&self, target: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
        let account = self.load_account(&target.account_id).await?;
        if msg.attachments.is_empty() && msg.text.trim().is_empty() {
            return Err(ImError::Protocol("empty dingtalk message".into()));
        }

        if let Some(webhook) = account.webhook_url.as_deref().filter(|s| !s.is_empty()) {
            if !msg.attachments.is_empty() {
                return Err(ImError::Protocol(
                    "dingtalk group webhooks cannot upload files; nothing was sent".into(),
                ));
            }
            let req = self.client.post(webhook).json(&json!({
                "msgtype": "markdown",
                "markdown": Template::markdown(&msg.text).params,
            }));
            request("webhook", req).await?;
            // Custom webhooks acknowledge with errcode=0 but have no message ID.
            return Ok(DeliveryReceipt {
                message_id: format!("webhook:{}", uuid::Uuid::new_v4()),
                sent_at: Utc::now(),
            });
        }

        let recipient = destination(&target.chat_id)?;
        let mut uploads = Vec::with_capacity(msg.attachments.len());
        for attachment in &msg.attachments {
            uploads.push(upload::Upload::open(attachment).await?);
        }
        let token = self.access_token(&account).await?;
        let robot_code = account
            .robot_code
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&account.app_key);
        let mut messages = Vec::with_capacity(uploads.len() + 1);
        for upload in uploads {
            messages.push(self.upload(&token, upload).await?);
        }
        if !msg.text.trim().is_empty() {
            messages.push(Template::markdown(&msg.text));
        }

        // Upload all resources before sending any message. Return the last
        // attachment's receipt even when a separate caption follows.
        let mut receipt = None;
        for (i, message) in messages.into_iter().enumerate() {
            let result = self
                .post_message(&token, robot_code, &recipient, message)
                .await;
            let sent = match result {
                Err(e) if i > 0 => {
                    let part = if i == msg.attachments.len() {
                        "caption"
                    } else {
                        "attachment"
                    };
                    return Err(ImError::Protocol(format!(
                        "{i} dingtalk attachment(s) already sent; {part} failed: {e}"
                    )));
                }
                other => other?,
            };
            if i == 0 || i < msg.attachments.len() {
                receipt = Some(sent);
            }
        }
        receipt.ok_or_else(|| ImError::Protocol("empty dingtalk message".into()))
    }

    async fn disconnect(&self) -> ImResult<()> {
        for acc in self.state.list_channel_accounts("dingtalk").await {
            let _ = self.state.remove_account("dingtalk", &acc.account_id).await;
        }
        self.tokens.lock().await.clear();
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }
}
