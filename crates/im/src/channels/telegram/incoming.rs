use super::TelegramAccount;
use crate::channel::{AttachmentKind, ChatTarget, InboundEvent, InboundMessage};
use crate::inbound::{RemoteFile, Source, MAX_FILES};
use chrono::Utc;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use tokio::sync::mpsc;
use tokio::time::{sleep_until, Duration, Instant};

fn media(m: &Value) -> Option<RemoteFile> {
    use AttachmentKind::*;
    let photo = m["photo"].as_array().and_then(|sizes| {
        sizes.iter().max_by_key(|p| {
            let area = p["width"]
                .as_u64()
                .unwrap_or(0)
                .saturating_mul(p["height"].as_u64().unwrap_or(0));
            (area, p["file_size"].as_u64())
        })
    });
    // Telegram also sends a document for animations. Use only the specific field.
    let (f, fallback, kind) = if let Some(p) = photo {
        (p, "photo.jpg", Image)
    } else {
        [
            ("video", "video.mp4", Video),
            ("video_note", "video_note.mp4", Video),
            ("animation", "animation.mp4", Video),
            ("voice", "voice.ogg", Audio),
            ("audio", "audio.mp3", Audio),
            ("document", "document.bin", File),
        ]
        .into_iter()
        .find_map(|(key, name, kind)| m[key].is_object().then_some((&m[key], name, kind)))?
    };
    let name = f["file_name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback);
    let mime = f["mime_type"].as_str().or(photo.map(|_| "image/jpeg"));
    let mut file = RemoteFile::from_metadata(
        Source::Telegram(f["file_id"].as_str().unwrap_or_default().to_owned()),
        Some(name),
        mime,
        f["file_size"].as_u64(),
    );
    if kind != File {
        file.kind = kind;
    }
    Some(file)
}

fn addressed(account: &TelegramAccount, text: &str) -> bool {
    let Some(bot) = account
        .bot_username
        .as_deref()
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let username_char = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices('@').any(|(i, _)| {
        let prefix = &text[..i];
        let command = prefix
            .strip_prefix('/')
            .is_some_and(|s| !s.is_empty() && s.chars().all(username_char));
        let name = text[i + 1..]
            .split(|c| !username_char(c))
            .next()
            .unwrap_or_default();
        (command || !prefix.ends_with(username_char)) && name.eq_ignore_ascii_case(bot)
    })
}

fn text(m: &Value) -> Option<&str> {
    m["text"]
        .as_str()
        .or_else(|| m["caption"].as_str())
        .map(str::trim)
}

pub(super) async fn dispatch(
    account: &TelegramAccount,
    m: &Value,
    tx: &mpsc::Sender<InboundEvent>,
    parts: &mpsc::Sender<Part>,
) {
    let Some(chat) = m["chat"]["id"].as_i64() else {
        return;
    };
    let file = media(m);
    let body = text(m).unwrap_or_default();
    if body.is_empty() && file.is_none() {
        return;
    }
    let is_group = m["chat"]["type"] != "private";
    // Anonymous admins share a synthetic `from`; use the actual sending chat instead.
    let sender = m.get("sender_chat").unwrap_or(&m["from"]);
    let sender_id = match sender["id"].as_i64() {
        Some(id) => id,
        None if !is_group => chat,
        None => return,
    };
    let id = m["message_id"].as_i64();
    let reply = &m["reply_to_message"];
    let msg = InboundMessage {
        message_id: id
            .map(|n| n.to_string())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        target: ChatTarget {
            channel_id: "telegram".into(),
            account_id: account.account_id.clone(),
            chat_id: chat.to_string(),
            thread_id: m["message_thread_id"].as_i64().map(|n| n.to_string()),
        },
        sender_id: sender_id.to_string(),
        sender_name: sender["username"].as_str().map(str::to_owned),
        text: body.to_owned(),
        attachments: vec![],
        quote_message_id: reply["message_id"].as_i64().map(|n| n.to_string()),
        quote_text: text(reply).map(str::to_owned),
        timestamp: Utc::now(),
        is_group,
        // A slash command is allowed as text, never as a substitute for a
        // group mention on a download. Quoting the bot isn't an @ either.
        mentioned_bot: !is_group
            || (file.is_none() && body.starts_with('/'))
            || addressed(account, body),
    };
    let group = m["media_group_id"].as_str().filter(|s| !s.is_empty());
    let event = match (file, group, id) {
        (Some(file), Some(group), Some(id)) => {
            let _ = parts
                .send(Part {
                    group: group.to_owned(),
                    id,
                    msg,
                    file,
                })
                .await;
            return;
        }
        (Some(file), _, _) => InboundEvent::Media(msg, vec![file]),
        (None, _, _) => InboundEvent::Message(msg),
    };
    let _ = tx.send(event).await;
}

const MAX_ALBUMS: usize = 64;

pub(super) struct Part {
    group: String,
    id: i64,
    msg: InboundMessage,
    file: RemoteFile,
}

struct Album {
    deadline: Instant,
    items: BTreeMap<i64, Part>,
}

impl Album {
    fn matches(&self, part: &Part) -> bool {
        let first = self.items.first_key_value().unwrap().1;
        first.group == part.group
            && first.msg.target == part.msg.target
            && first.msg.sender_id == part.msg.sender_id
    }

    fn finish(self) -> InboundEvent {
        let mut items = self.items.into_values();
        let Part { mut msg, file, .. } = items.next().unwrap();
        let mut files = vec![file];
        for item in items {
            msg.mentioned_bot |= item.msg.mentioned_bot;
            if !item.msg.text.is_empty() {
                if !msg.text.is_empty() {
                    msg.text.push('\n');
                }
                msg.text.push_str(&item.msg.text);
            }
            files.push(item.file);
        }
        InboundEvent::Media(msg, files)
    }
}

pub(super) async fn collect_albums(
    mut rx: mpsc::Receiver<Part>,
    tx: &mpsc::Sender<InboundEvent>,
    window: Duration,
) {
    // Fixed deadlines keep arrival order and prevent duplicates from postponing delivery.
    let mut pending = VecDeque::<Album>::new();
    loop {
        let deadline = pending.front().map(|a| a.deadline);
        let part = tokio::select! {
            biased;
            _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                if tx.send(pending.pop_front().unwrap().finish()).await.is_err() { return; }
                continue;
            }
            Some(part) = rx.recv() => part,
            else => return,
        };
        if let Some(album) = pending.iter_mut().find(|a| a.matches(&part)) {
            if album.items.len() <= MAX_FILES {
                album.items.entry(part.id).or_insert(part);
            } else if part.msg.mentioned_bot {
                // A late mention must still allow the hub to report the overflow.
                album.items.values_mut().next().unwrap().msg.mentioned_bot = true;
            }
        } else {
            if pending.len() == MAX_ALBUMS
                && tx
                    .send(pending.pop_front().unwrap().finish())
                    .await
                    .is_err()
            {
                return;
            }
            pending.push_back(Album {
                deadline: Instant::now() + window,
                items: BTreeMap::from([(part.id, part)]),
            });
        }
    }
}

#[cfg(test)]
#[path = "incoming_tests.rs"]
mod tests;
