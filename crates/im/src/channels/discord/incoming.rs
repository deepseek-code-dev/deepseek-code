use super::snowflake;
use crate::channel::{CardActionEvent, ChatTarget, InboundEvent, InboundMessage};
use crate::inbound::{RemoteFile, Source, MAX_FILES};
use chrono::Utc;
use serde_json::Value;
use std::collections::HashMap;

fn id(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| snowflake(s))
}

// MESSAGE_CREATE includes the leaf channel ID, not its parent. Keep the
// Gateway's thread index across RESUME, not across a fresh READY.
#[derive(Default)]
pub(super) struct Threads {
    parents: HashMap<String, String>,
    /// The role Discord makes for each bot, by role ID. It has the bot's name
    /// and is offered next to it, so mentioning it means the bot.
    bot_roles: HashMap<String, String>,
}

impl Threads {
    fn add(&mut self, thread: &Value) {
        if let (Some(leaf), Some(parent)) = (id(&thread["id"]), id(&thread["parent_id"])) {
            self.parents.insert(leaf.into(), parent.into());
        }
    }

    pub(super) fn update(&mut self, event: &str, data: &Value) {
        match event {
            "GUILD_CREATE" | "THREAD_LIST_SYNC" => {
                for thread in data["threads"].as_array().into_iter().flatten() {
                    self.add(thread);
                }
                for role in data["roles"].as_array().into_iter().flatten() {
                    if let (Some(role), Some(bot)) = (id(&role["id"]), id(&role["tags"]["bot_id"])) {
                        self.bot_roles.insert(role.into(), bot.into());
                    }
                }
            }
            "THREAD_CREATE" | "THREAD_UPDATE" => self.add(data),
            "THREAD_DELETE" => {
                if let Some(leaf) = id(&data["id"]) {
                    self.parents.remove(leaf);
                }
            }
            _ => {}
        }
    }

    fn target(&self, bot: &str, data: &Value) -> Option<ChatTarget> {
        let leaf = id(&data["channel_id"])?;
        let parent = self.parents.get(leaf).map(String::as_str).or_else(|| {
            let channel = &data["channel"];
            if matches!(channel["type"].as_u64(), Some(10..=12)) {
                id(&channel["parent_id"])
            } else {
                None
            }
        });
        Some(ChatTarget {
            channel_id: "discord".into(),
            account_id: bot.into(),
            chat_id: parent.unwrap_or(leaf).into(),
            thread_id: parent.map(|_| leaf.into()),
        })
    }

    pub(super) fn message(&self, bot: &str, data: &Value) -> Option<InboundEvent> {
        let author = &data["author"];
        let sender = id(&author["id"])?;
        if sender == bot
            || author["bot"] == true
            || author["system"] == true
            || !data["webhook_id"].is_null()
            || !matches!(data["type"].as_u64(), Some(0 | 19))
        {
            return None;
        }
        let group = !data["guild_id"].is_null();
        let content = data["content"].as_str().unwrap_or_default();
        let ids = |key: &str| data[key].as_array().into_iter().flatten();
        let mut mentions = Vec::new();
        if ids("mentions").any(|user| user["id"] == bot) {
            mentions.extend([format!("<@{bot}>"), format!("<@!{bot}>")]);
        }
        mentions.extend(
            ids("mention_roles")
                .filter_map(id)
                .filter(|role| self.bot_roles.get(*role).is_some_and(|owner| owner == bot))
                .map(|role| format!("<@&{role}>")),
        );
        // A reply ping or a look-alike in a code block is not an explicit mention.
        let mentioned = mentions.iter().any(|mention| content.contains(mention));
        if group && !mentioned {
            return None;
        }
        let mut text = content.to_owned();
        for mention in &mentions {
            text = text.replace(mention, "");
        }
        let mut text = text.trim().to_owned();
        // Removing an inline mention must not manufacture a call command
        // (e.g. `jo<@id>in`). Require one leading mention. Phones write `Join`.
        if group {
            if let Some(command) = ["join", "leave"].into_iter().find(|c| text.eq_ignore_ascii_case(c)) {
                let content = content.trim();
                if !mentions
                    .iter()
                    .filter_map(|mention| content.strip_prefix(mention.as_str()))
                    .any(|rest| rest.trim().eq_ignore_ascii_case(command))
                {
                    return None;
                }
                text = command.into();
            }
        }
        let files: Vec<_> = data["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .take(MAX_FILES + 1)
            .map(|file| {
                RemoteFile::from_metadata(
                    Source::Discord(file["url"].as_str().unwrap_or_default().into()),
                    file["filename"].as_str(),
                    file["content_type"].as_str(),
                    file["size"].as_u64(),
                )
            })
            .collect();
        if text.is_empty() && files.is_empty() {
            return None;
        }
        let msg = InboundMessage {
            message_id: id(&data["id"])?.into(),
            target: self.target(bot, data)?,
            sender_id: sender.into(),
            sender_name: author["username"].as_str().map(str::to_owned),
            text,
            attachments: vec![],
            quote_message_id: id(&data["message_reference"]["message_id"]).map(str::to_owned),
            quote_text: data["referenced_message"]["content"]
                .as_str()
                .map(str::to_owned),
            timestamp: Utc::now(),
            is_group: group,
            mentioned_bot: mentioned,
        };
        Some(if files.is_empty() {
            InboundEvent::Message(msg)
        } else {
            InboundEvent::Media(msg, files)
        })
    }

    pub(super) fn button(&self, bot: &str, data: &Value) -> Option<CardActionEvent> {
        if data["type"] != 3
            || data["data"]["component_type"] != 2
            || data["application_id"] != bot
            || data["message"]["author"]["id"] != bot
        {
            return None;
        }
        let user = if data["guild_id"].is_null() {
            &data["user"]
        } else {
            &data["member"]["user"]
        };
        let custom = data["data"]["custom_id"].as_str()?;
        if user["bot"] == true || !custom.starts_with("approve|") {
            return None;
        }
        Some(CardActionEvent {
            action_id: id(&data["id"])?.into(),
            target: self.target(bot, data)?,
            sender_id: id(&user["id"])?.into(),
            callback_data: custom.into(),
            message_id: Some(id(&data["message"]["id"])?.into()),
        })
    }
}
