//! Built-in `ImNotify` tool: lets DeepSeek Code list connected IM platforms/users
//! and proactively push text or local files to a selected platform & recipient.

use anyhow::{bail, Result};
use chrono::Utc;
use deepseek_code_im::channel::{
    Attachment, AttachmentKind, ChatTarget, ImChannel, OutboundMessage,
};
use deepseek_code_im::channels::dingtalk::DingTalkChannel;
use deepseek_code_im::channels::discord::DiscordChannel;
use deepseek_code_im::channels::hula::HulaChannel;
use deepseek_code_im::channels::feishu::FeishuChannel;
use deepseek_code_im::channels::qq::{QqAccount, QqChannel};
use deepseek_code_im::channels::slack::SlackChannel;
use deepseek_code_im::channels::telegram::TelegramChannel;
use deepseek_code_im::channels::wechat::{WeChatAccount, WeChatChannel};
use deepseek_code_im::channels::{is_builtin, normalize_channel_id, BUILTIN_CHANNELS};
use deepseek_code_im::state::{ImStateSnapshot, ImStateStore, PendingNotification};
use deepseek_code_im::ImError;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const IM_NOTIFY_NAME: &str = "ImNotify";

pub(super) fn definition() -> super::ToolDefinition {
    super::ToolDefinition {
        summary: Some("List connected IM platforms/users and push messages or files to a selected IM recipient.".into()),
        name: IM_NOTIFY_NAME.into(),
        description: "Send proactive notifications or files to connected IM platforms (e.g. WeChat iLink) and selected users. Always call with action='list_targets' first when you don't know which platform/account/user to target.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list_targets", "send"],
                    "description": "Use 'list_targets' to inspect connected IM platforms, accounts, and known recipients; use 'send' to push a message or file."
                },
                "channel": {
                    "type": "string",
                    "description": "Filter or select the IM channel (e.g. 'lark', 'feishu', 'wechat', 'hula'). HuLa: text only, use the room ID as chat_id. For send, omit only if one channel is configured."
                },
                "account_id": {
                    "type": "string",
                    "description": "Filter or select the bot by account_id. Specify it for multiple accounts and always use the exact ID for a DingTalk fixed-group webhook."
                },
                "chat_id": {
                    "type": "string",
                    "description": "Filter or select the recipient chat ID. Use an explicit verified ID. Discord: DM channel or guild channel ID, not a user ID. DingTalk app: staff userId or group:<openConversationId>. A custom webhook always goes to its fixed group."
                },
                "thread_id": {
                    "type": "string",
                    "description": "Known thread from list_targets. Specify its chat_id too. Supported for Lark, Feishu, Slack, Discord and Telegram."
                },
                "text": {
                    "type": "string",
                    "description": "Message text to push."
                },
                "file_path": {
                    "type": "string",
                    "description": "One local file to send on a supported channel. Discord: image or file up to 10 MiB. Lark/Feishu: image, Opus, MP4 or file up to 30 MB. DingTalk app (not webhook): image, MP4 or file up to 20 MB; Ogg/AMR voice up to 2 MB. Optional text is sent separately."
                }
            },
            "required": ["action"]
        }),
    }
}

fn resolve_im_dir() -> Result<PathBuf> {
    let data_dir = crate::runtime::resolve_default_data_dir()?;
    let target = crate::data_layout::DataLayout::from_root(&data_dir)
        .state_root()
        .join("im");
    let legacy_state = data_dir.join("im").join("state.json");
    let target_state = target.join("state.json");
    if legacy_state.exists() && !target_state.exists() {
        let _ = std::fs::create_dir_all(&target);
        let _ = std::fs::rename(&legacy_state, &target_state);
    }
    Ok(target)
}

pub(super) async fn execute(input: Value, cwd: &str) -> Result<Value> {
    deepseek_code_im::i18n::set_language_source(crate::config::ui_language::is_chinese);
    let action = input["action"]
        .as_str()
        .unwrap_or("list_targets")
        .trim()
        .to_ascii_lowercase();

    for field in ["channel", "account_id", "chat_id", "thread_id", "file_path"] {
        if let Some(value) = input.get(field) {
            if !value.as_str().is_some_and(|v| !v.trim().is_empty()) {
                bail!("{field} must be a non-empty string when provided");
            }
        }
    }
    let im_dir = resolve_im_dir()?;
    let state = Arc::new(ImStateStore::open(im_dir.join("state.json"))?);
    let _ = state.sync_accounts_from_disk().await;

    match action.as_str() {
        "list_targets" => state.read(|s| list_targets(s, &input)).await,
        "send" => send_message(&state, &im_dir.join("media"), &input, cwd).await,
        other => bail!("Unknown ImNotify action '{other}'; expected 'list_targets' or 'send'"),
    }
}

fn channel_filter(input: &Value) -> Result<Option<String>> {
    let channel = input["channel"].as_str().map(normalize_channel_id);
    if let Some(id) = &channel {
        if !is_builtin(id) {
            bail!(
                "Unsupported channel '{id}'. Built-in channels: {}.",
                BUILTIN_CHANNELS.join(", ")
            );
        }
    }
    Ok(channel)
}

fn has_session_or_token(snapshot: &ImStateSnapshot, key: &str) -> bool {
    snapshot.bindings.contains_key(key) || snapshot.context_tokens.contains_key(key)
}

fn fixed_group_webhook(data: &Value) -> bool {
    data["webhook_url"].as_str().is_some_and(|s| !s.is_empty())
}

fn list_targets(snapshot: &ImStateSnapshot, input: &Value) -> Result<Value> {
    let channel = channel_filter(input)?;
    let account = input["account_id"].as_str().map(str::trim);
    let mut selected = BTreeSet::new();
    let mut accounts = Vec::new();
    let mut recipients = Vec::new();
    let mut seen_targets = BTreeSet::new();

    for acc in snapshot.accounts.values() {
        if channel.as_ref().is_some_and(|id| id != &acc.channel_id)
            || account.is_some_and(|id| id != acc.account_id)
        {
            continue;
        }
        selected.insert((acc.channel_id.as_str(), acc.account_id.as_str()));
        let mut info = json!({
            "channel": acc.channel_id,
            "account_id": acc.account_id,
            "display_name": acc.display_name,
        });
        if acc.channel_id == "dingtalk" {
            info["fixed_group_webhook"] = json!(fixed_group_webhook(&acc.data));
        }
        accounts.push(info);

        if acc.channel_id == "hula" {
            if let Some(room) = acc.data["room"].as_str() {
                if seen_targets.insert(format!("hula:{}:{room}", acc.account_id)) {
                    recipients.push(json!({
                        "channel": "hula",
                        "account_id": acc.account_id,
                        "chat_id": room,
                        "display_name": "Owner DM",
                        "reply_only": false,
                    }));
                }
            }
        }

        // Default user target from WeChatAccount.ilink_user_id if present.
        if acc.channel_id == "wechat" {
            if let Ok(wa) = serde_json::from_value::<WeChatAccount>(acc.data.clone()) {
                if let Some(uid) = wa.ilink_user_id.filter(|s| !s.is_empty()) {
                    let key = format!("wechat:{}:{uid}", acc.account_id);
                    if seen_targets.insert(key.clone()) {
                        recipients.push(json!({
                            "channel": "wechat",
                            "account_id": acc.account_id,
                            "chat_id": uid,
                            "display_name": acc.display_name,
                            "has_reply_window": snapshot.context_tokens.contains_key(&key),
                        }));
                    }
                }
            }
        }
    }

    // A command like /help can receive a reply without creating a model session.
    // Only use the conversation keys, never expose the cached message bodies.
    let replied = snapshot
        .sent_messages
        .iter()
        .filter_map(|(key, replies)| (!replies.is_empty()).then_some(key));
    for conv_key in snapshot
        .bindings
        .keys()
        .chain(snapshot.context_tokens.keys())
        .chain(replied)
    {
        if !seen_targets.insert(conv_key.clone()) {
            continue;
        }
        let mut parts = conv_key.splitn(3, ':');
        let (Some(channel), Some(account), Some(chat)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if !selected.contains(&(channel, account)) {
            continue;
        }
        // These chat IDs can contain a colon (user:..., group:...), not a thread.
        let (chat, thread) = if matches!(channel, "qq" | "dingtalk") {
            (chat, None)
        } else {
            chat.split_once(':')
                .map_or((chat, None), |(id, root)| (id, Some(root)))
        };
        recipients.push(json!({
            "channel": channel,
            "account_id": account,
            "chat_id": chat,
            "thread_id": thread,
            "has_reply_window": snapshot.context_tokens.contains_key(conv_key),
            "reply_only": !has_session_or_token(snapshot, conv_key),
        }));
    }
    recipients.retain(|target| {
        ["chat_id", "thread_id"].iter().all(|&key| {
            input[key]
                .as_str()
                .is_none_or(|id| target[key] == id.trim())
        })
    });

    Ok(json!({
        "connected_accounts": accounts,
        "recipients": recipients,
    }))
}

async fn send_message(
    state: &Arc<ImStateStore>,
    media_dir: &Path,
    input: &Value,
    cwd: &str,
) -> Result<Value> {
    let text = input["text"].as_str().unwrap_or("").trim().to_string();
    let file_path_raw = input["file_path"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if text.is_empty() && file_path_raw.is_none() {
        bail!("ImNotify(send) requires at least 'text' or 'file_path'");
    }

    let channel_id = match channel_filter(input)? {
        Some(channel) => channel,
        None => {
            let mut channels = state
                .read(|s| {
                    s.accounts
                        .values()
                        .map(|a| a.channel_id.clone())
                        .collect::<BTreeSet<_>>()
                })
                .await;
            match channels.len() {
                0 => bail!("No IM accounts are configured"),
                1 => channels.pop_first().unwrap(),
                _ => {
                    return Ok(json!({
                        "status": "ambiguous_target",
                        "message": "Multiple IM channels are configured. Please specify 'channel'.",
                        "channels": channels,
                    }))
                }
            }
        }
    };

    let mut accounts = state.list_channel_accounts(&channel_id).await;
    if accounts.is_empty() {
        bail!("No {channel_id} account is configured. Run `dcl im login {channel_id}` first.");
    }

    let requested_account = input["account_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(id) = requested_account {
        let exact = accounts.iter().any(|a| a.account_id == id);
        accounts
            .retain(|a| a.account_id == id || (!exact && a.display_name.as_deref() == Some(id)));
        if accounts.is_empty() {
            bail!("{channel_id} account '{id}' not found");
        }
    }
    let account_record = match accounts.len() {
        1 => accounts.pop().unwrap(),
        _ => {
            let choices: Vec<_> = accounts
                .iter()
                .map(|a| json!({ "account_id": a.account_id, "user": a.display_name }))
                .collect();
            return Ok(json!({
                "status": "ambiguous_target",
                "message": format!("Multiple {channel_id} accounts are configured. Please specify 'account_id' (and optionally 'chat_id')."),
                "accounts": choices,
            }));
        }
    };

    let thread = input["thread_id"].as_str().map(str::trim);
    if thread.is_some() && input["chat_id"].is_null() {
        bail!("thread_id requires an explicit chat_id");
    }
    let default_chat_id = match channel_id.as_str() {
        "wechat" => serde_json::from_value::<WeChatAccount>(account_record.data.clone())
            .ok()
            .and_then(|wa| wa.ilink_user_id),
        // The QQ user who bound the bot by QR code.
        "qq" => serde_json::from_value::<QqAccount>(account_record.data.clone())
            .ok()
            .and_then(|account| account.owner_openid)
            .map(|openid| format!("user:{openid}")),
        "lark" | "feishu" if input["chat_id"].is_null() => {
            let filter = json!({"channel":channel_id, "account_id":account_record.account_id});
            let targets = state.read(|s| list_targets(s, &filter)).await?;
            let recipients = targets["recipients"].as_array().unwrap();
            match recipients.as_slice() {
                // A cached reply alone must never create a new automatic destination.
                [one] if one["thread_id"].is_null() && one["reply_only"] == false => {
                    one["chat_id"].as_str().map(str::to_owned)
                }
                [] => None,
                _ => {
                    return Ok(json!({
                        "status": "ambiguous_target",
                        "message": "Please specify 'chat_id' and, for a thread, 'thread_id'.",
                        "recipients": recipients,
                    }))
                }
            }
        }
        _ => None,
    };

    let chat_id = input["chat_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(default_chat_id)
        .ok_or_else(|| anyhow::anyhow!("chat_id is required for {channel_id}"))?;

    // Never infer a fixed group for a message addressed to an employee.
    if channel_id == "dingtalk" && fixed_group_webhook(&account_record.data) {
        if requested_account != Some(account_record.account_id.as_str()) {
            bail!("DingTalk webhook sends to a fixed group; verify it and specify the exact account_id");
        }
        if chat_id.starts_with("group:") || chat_id.starts_with("user:") {
            bail!("DingTalk webhook cannot select a user or group by ID; use an app robot instead");
        }
    }

    let target = ChatTarget {
        channel_id: channel_id.clone(),
        account_id: account_record.account_id.clone(),
        chat_id: chat_id.clone(),
        thread_id: thread.map(str::to_owned),
    };
    if let Some(id) = thread {
        match channel_id.as_str() {
            "lark" | "feishu" | "slack" => {}
            "discord" if id.parse::<u64>().is_ok_and(|n| n > 0) => {}
            "telegram" if id.parse::<i64>().is_ok_and(|n| n > 0) => {}
            _ => bail!("Invalid or unsupported thread_id for {channel_id}"),
        }
        let key = target.conversation_key();
        if !state
            .read(|s| {
                has_session_or_token(s, &key)
                    || s.sent_messages.get(&key).is_some_and(|v| !v.is_empty())
            })
            .await
        {
            bail!("Unknown thread for this account and chat; check list_targets");
        }
    }

    let mut msg = OutboundMessage {
        text: text.clone(),
        proactive: true,
        ..Default::default()
    };

    let mut resolved_file: Option<PathBuf> = None;
    if let Some(raw_p) = file_path_raw {
        let p = Path::new(raw_p);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new(cwd).join(p)
        };
        crate::runtime::ensure_account_allows(&full)?;
        if !full.is_file() {
            bail!("Attachment file not found: {}", full.display());
        }
        let filename = full
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();
        msg.attachments.push(Attachment {
            kind: AttachmentKind::from_path(&full),
            path: full.clone(),
            filename,
            mime_type: None,
            transcript: None,
        });
        resolved_file = Some(full);
    }

    let sender: Box<dyn ImChannel> = match channel_id.as_str() {
        "wechat" => Box::new(WeChatChannel::new(state.clone(), media_dir.to_path_buf())?),
        "feishu" => Box::new(FeishuChannel::feishu(state.clone())?),
        "lark" => Box::new(FeishuChannel::lark(state.clone())?),
        "dingtalk" => Box::new(DingTalkChannel::new(state.clone())?),
        "hula" => Box::new(HulaChannel::new(state.clone())?),
        "telegram" => Box::new(TelegramChannel::new(state.clone())?),
        "slack" => Box::new(SlackChannel::new(state.clone())?),
        "discord" => Box::new(DiscordChannel::new(state.clone())?),
        "qq" => Box::new(QqChannel::new(state.clone())?),
        _ => bail!("Unsupported channel '{channel_id}'"),
    };
    if !msg.attachments.is_empty() && !sender.capabilities().supports_media_send {
        bail!("{channel_id} does not support file uploads; nothing was sent");
    }
    match sender.send(&target, msg).await {
        Ok(receipt) => Ok(json!({
            "status": "sent",
            "channel": channel_id,
            "account_id": target.account_id,
            "chat_id": target.chat_id,
            "thread_id": target.thread_id,
            "message_id": receipt.message_id,
            "sent_at": receipt.sent_at.to_rfc3339(),
        })),
        Err(ImError::ReplyWindowClosed(reason)) => {
            state
                .enqueue_pending_notification(PendingNotification {
                    id: uuid::Uuid::new_v4().to_string(),
                    target: target.clone(),
                    text,
                    file_path: resolved_file,
                    created_at: Utc::now(),
                })
                .await?;
            Ok(json!({
                "status": "queued",
                "channel": channel_id,
                "account_id": target.account_id,
                "chat_id": target.chat_id,
                "reason": reason,
                "message": "Reply window is currently closed; message has been queued and will be delivered automatically on the user's next message.",
            }))
        }
        Err(e) => bail!("Failed to send IM message: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepseek_code_im::state::AccountRecord;

    fn account(channel: &str, id: &str) -> AccountRecord {
        AccountRecord {
            channel_id: channel.into(),
            account_id: id.into(),
            display_name: Some("same name".into()),
            data: Value::Null,
            updated_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn discord_lists_only_known_targets_and_rejects_a_mismatched_parent() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let mut bot = account("discord", "11");
        bot.data = json!({"bot_token":"fixture-only"});
        state.save_account(bot).await.unwrap();
        state.record_sent("discord:11:22:33", "44".into(), "private reply".into()).await.unwrap();
        let mut input = json!({"channel":"discord", "account_id":"11", "text":"done"});
        let listed = state.read(|s| list_targets(s, &input)).await.unwrap();
        assert_eq!(listed["recipients"][0]["chat_id"], "22");
        assert_eq!(listed["recipients"][0]["thread_id"], "33");
        assert!(!listed.to_string().contains("fixture-only"));
        assert!(!listed.to_string().contains("private reply"));
        input["chat_id"] = json!("23");
        input["thread_id"] = json!("33");
        let error = send_message(&state, dir.path(), &input, "").await.unwrap_err();
        assert!(error.to_string().contains("Unknown thread"));
    }

    #[tokio::test]
    async fn hula_lists_owner_once_and_sends_only_to_an_explicit_room() {
        use axum::{routing::post, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/api/im/anyUser/bot/sendMessage",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["roomId"], "8");
                assert_eq!(body["text"], "done");
                Json(json!({"code": 200, "success": true, "data": {"messageId": "99"}}))
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let mut bot = account("hula", "42");
        bot.data = json!({"room":"8", "owner":"7", "origin":origin, "token":"test-only"});
        state.save_account(bot).await.unwrap();
        state.record_sent("hula:42:8", "1".into(), "earlier reply".into()).await.unwrap();
        let mut input = json!({"channel":"hula", "account_id":"42", "text":"done"});
        let listed = state.read(|s| list_targets(s, &input)).await.unwrap();
        assert_eq!(listed["recipients"].as_array().unwrap().len(), 1);
        assert!(!listed.to_string().contains("test-only"));
        assert!(!listed.to_string().contains("earlier reply"));
        assert!(send_message(&state, dir.path(), &input, "").await.is_err());
        input["chat_id"] = listed["recipients"][0]["chat_id"].clone();
        let result = send_message(&state, dir.path(), &input, "").await.unwrap();
        assert_eq!(result["message_id"], "99");
        input["text"] = json!("x".repeat(1025));
        assert!(send_message(&state, dir.path(), &input, "").await.is_err());
    }

    #[test]
    fn dingtalk_lists_group_ids_and_distinguishes_webhooks_without_exposing_urls() {
        let mut s = ImStateSnapshot::default();
        let mut webhook = account("dingtalk", "webhook");
        webhook.data = json!({"webhook_url":"private-address"});
        s.accounts.insert("dingtalk:webhook".into(), webhook);
        s.accounts
            .insert("dingtalk:bot".into(), account("dingtalk", "bot"));
        s.context_tokens
            .insert("dingtalk:bot:group:cidXYZ==".into(), String::new());
        let listed = list_targets(&s, &json!({"channel":"dingtalk"})).unwrap();
        assert!(!listed.to_string().contains("private-address"));
        for bot in listed["connected_accounts"].as_array().unwrap() {
            assert_eq!(bot["fixed_group_webhook"], bot["account_id"] == "webhook");
        }
        assert_eq!(listed["recipients"][0]["chat_id"], "group:cidXYZ==");
        assert!(listed["recipients"][0]["thread_id"].is_null());
    }

    #[test]
    fn list_filters_channels_accounts_chats_and_threads() {
        let mut s = ImStateSnapshot::default();
        for (channel, id) in [("lark", "one"), ("lark", "two"), ("qq", "bot")] {
            s.accounts
                .insert(format!("{channel}:{id}"), account(channel, id));
        }
        for key in [
            "lark:one:oc_a",
            "lark:one:oc_b:om_root",
            "lark:two:oc_c",
            "qq:bot:user:abc",
        ] {
            s.context_tokens.insert(key.into(), String::new());
        }
        let input = json!({"channel":"LARK", "account_id":"one", "chat_id":"oc_b"});
        let result = list_targets(&s, &input).unwrap();
        assert_eq!(result["connected_accounts"].as_array().unwrap().len(), 1);
        assert_eq!(result["recipients"].as_array().unwrap().len(), 1);
        assert_eq!(result["recipients"][0]["thread_id"], "om_root");
        let qq = list_targets(&s, &json!({"channel":"qqbot"})).unwrap();
        assert_eq!(qq["recipients"][0]["chat_id"], "user:abc");
        assert!(qq["recipients"][0]["thread_id"].is_null());
        assert!(list_targets(&s, &json!({"channel":"typo"})).is_err());
    }

    #[tokio::test]
    async fn dingtalk_webhook_cannot_be_inferred_or_redirected_by_chat_id() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let mut webhook = account("dingtalk", "webhook");
        webhook.data = json!({"webhook_url":"private-address"});
        state.save_account(webhook).await.unwrap();
        let mut input = json!({"channel":"dingtalk", "chat_id":"employee", "text":"private"});
        let err = send_message(&state, dir.path(), &input, "")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("fixed group"));
        input["account_id"] = json!("webhook");
        for id in ["user:employee", "group:other"] {
            input["chat_id"] = json!(id);
            let err = send_message(&state, dir.path(), &input, "")
                .await
                .unwrap_err();
            assert!(err.to_string().contains("cannot select"));
        }
    }

    #[tokio::test]
    async fn command_replies_are_discoverable_but_never_implicit_destinations() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        state.save_account(account("feishu", "bot")).await.unwrap();
        let key = "feishu:bot:oc_a";
        for chat in [key, "feishu:other:oc_b", "lark:bot:oc_c"] {
            state
                .record_sent(chat, "om_test".into(), "private reply".into())
                .await
                .unwrap();
        }
        let input = json!({"channel":"feishu", "account_id":"bot", "text":"test"});
        let listed = state.read(|s| list_targets(s, &input)).await.unwrap();
        let targets = listed["recipients"].as_array().unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0]["chat_id"], "oc_a");
        assert_eq!(targets[0]["reply_only"], true);
        assert!(!listed.to_string().contains("private reply"));
        let result = send_message(&state, dir.path(), &input, "").await.unwrap();
        assert_eq!(result["status"], "ambiguous_target");

        state
            .update(|s| {
                s.context_tokens.insert(key.into(), String::new());
                s.sent_messages
                    .entry("feishu:bot:oc_empty".into())
                    .or_default();
            })
            .await
            .unwrap();
        let listed = state.read(|s| list_targets(s, &input)).await.unwrap();
        assert_eq!(listed["recipients"].as_array().unwrap().len(), 1);
        assert_eq!(listed["recipients"][0]["reply_only"], false);
    }

    #[tokio::test]
    async fn ambiguous_or_invalid_destinations_stop_before_sending() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let mut input = json!({"text":"test"});
        for id in ["a", "b"] {
            state.save_account(account("lark", id)).await.unwrap();
        }
        input["account_id"] = json!("same name");
        let result = send_message(&state, dir.path(), &input, "").await.unwrap();
        assert_eq!(result["accounts"].as_array().unwrap().len(), 2);
        state.save_account(account("wechat", "w")).await.unwrap();
        let result = send_message(&state, dir.path(), &input, "").await.unwrap();
        assert_eq!(result["status"], "ambiguous_target");
        assert_eq!(result["channels"], json!(["lark", "wechat"]));
        let input = json!({"channel":"lark", "account_id":"a", "chat_id":"oc_a",
            "thread_id":"om_wrong", "text":"test"});
        let err = send_message(&state, dir.path(), &input, "")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Unknown thread"));
    }

    #[tokio::test]
    async fn missing_attachment_never_degrades_to_a_caption() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        state.save_account(account("lark", "bot")).await.unwrap();
        let input = json!({"chat_id":"oc_a", "file_path":"missing.txt", "text":"caption"});
        let err = send_message(&state, dir.path(), &input, dir.path().to_str().unwrap())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Attachment file not found"));
    }
}
