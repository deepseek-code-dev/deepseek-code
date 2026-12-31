use super::{snowflake, DiscordChannel, MAX_FILE, MAX_TEXT};
use crate::channel::{Attachment, ChatTarget, DeliveryReceipt, OutboundMessage};
use crate::{ImError, ImResult};
use bytes::Bytes;
use chrono::Utc;
use reqwest::{multipart, Method};
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

pub(super) fn destination(target: &ChatTarget) -> ImResult<&str> {
    let leaf = target.thread_id.as_deref().unwrap_or(&target.chat_id);
    if !snowflake(&target.chat_id) || !snowflake(leaf) {
        return Err(ImError::Protocol(
            "Invalid Discord channel or thread ID".into(),
        ));
    }
    Ok(leaf)
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

// Split on a line boundary where possible; never bisect an astral character.
fn take_line(text: &str, limit: usize) -> (&str, &str) {
    let mut used = 0;
    for (i, c) in text.char_indices() {
        used += c.len_utf16();
        if used > limit {
            let end = text[..i].rfind('\n').map_or(i, |pos| pos + 1);
            return text.split_at(end);
        }
    }
    (text, "")
}

// Keep a fitting fenced block whole. Oversized blocks and incomplete live
// previews get balanced fences on every message, including the language tag.
pub(super) fn split(mut text: &str, limit: usize) -> Vec<String> {
    let limit = limit.clamp(16, MAX_TEXT);
    let mut parts = Vec::<String>::new();
    let mut append = |s: &str| {
        if let Some(last) = parts.last_mut().filter(|p| units(p) + units(s) <= limit) {
            last.push_str(s);
        } else if !s.trim().is_empty() {
            parts.push(s.into());
        }
    };
    while !text.is_empty() {
        let (mut plain, rest) = text.split_once("```").unwrap_or((text, ""));
        while !plain.is_empty() {
            let (piece, tail) = take_line(plain, limit);
            append(piece);
            plain = tail;
        }
        if rest.is_empty() {
            break;
        }
        let (code, tail) = rest.split_once("```").unwrap_or((rest, ""));
        text = tail;
        if units(code) + 6 <= limit {
            append(&format!("```{code}```"));
            continue;
        }
        let (lang, mut body) = code
            .split_once('\n')
            .filter(|(tag, _)| units(tag) + 10 <= limit && tag.len() <= 64)
            .unwrap_or(("", code));
        let space = limit - units(lang) - 8;
        while !body.is_empty() {
            let (piece, tail) = take_line(body, space);
            let newline = if piece.ends_with('\n') { "" } else { "\n" };
            append(&format!("```{lang}\n{piece}{newline}```"));
            body = tail;
        }
    }
    parts
}

fn components(msg: &OutboundMessage) -> ImResult<Value> {
    if msg.buttons.len() > 5 {
        return Err(ImError::Unsupported);
    }
    let mut buttons = Vec::new();
    for button in &msg.buttons {
        if !(1..=100).contains(&units(&button.callback_data))
            || !(1..=80).contains(&units(&button.label))
        {
            return Err(ImError::Protocol("Invalid Discord button length".into()));
        }
        let style = if button.danger {
            4
        } else if button.primary {
            1
        } else {
            2
        };
        buttons.push(
            json!({"type":2,"style":style,"label":button.label,"custom_id":button.callback_data}),
        );
    }
    Ok(if buttons.is_empty() {
        json!([])
    } else {
        json!([{"type":1,"components":buttons}])
    })
}

async fn upload(file: &Attachment) -> ImResult<(String, Bytes)> {
    if !file.path.symlink_metadata()?.is_file() {
        return Err(ImError::Protocol(
            "Discord upload requires a regular file".into(),
        ));
    }
    let handle = tokio::fs::File::open(&file.path).await?;
    let mut bytes = Vec::new();
    handle.take(MAX_FILE + 1).read_to_end(&mut bytes).await?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_FILE {
        return Err(ImError::Protocol(
            "Discord file must be nonempty and at most 10 MiB".into(),
        ));
    }
    Ok((
        crate::inbound::sanitize_filename(&file.filename),
        bytes.into(),
    ))
}

impl DiscordChannel {
    pub(super) async fn post(
        &self,
        target: &ChatTarget,
        msg: &OutboundMessage,
        edit: Option<&str>,
    ) -> ImResult<DeliveryReceipt> {
        let leaf = destination(target)?;
        let mut path = format!("/channels/{leaf}/messages");
        if let Some(id) = edit {
            if !snowflake(id) || !msg.attachments.is_empty() || units(&msg.text) > MAX_TEXT {
                return Err(ImError::Unsupported);
            }
            path.push('/');
            path.push_str(id);
        }
        let token = self.token(target).await?;
        let buttons = components(msg)?;
        let file = match msg.attachments.as_slice() {
            [] => None,
            [one] => Some(upload(one).await?),
            _ => return Err(ImError::Unsupported),
        };
        let mut parts = split(&msg.text, MAX_TEXT);
        if parts.is_empty() && file.is_some() {
            parts.push(String::new());
        }
        if msg.delivery_nonce.is_some() && (edit.is_some() || parts.len() != 1) {
            return Err(ImError::Unsupported);
        }
        let mut receipt = None;
        for (i, content) in parts.iter().enumerate() {
            let mut body =
                json!({"content":content,"allowed_mentions":{"parse":[],"replied_user":false}});
            if let Some(nonce) = &msg.delivery_nonce {
                body["nonce"] = json!(nonce);
                body["enforce_nonce"] = json!(true);
            }
            if i + 1 == parts.len() {
                body["components"] = buttons.clone();
            }
            if edit.is_none() && i == 0 {
                if let Some(id) = msg
                    .reply_to_message_id
                    .as_deref()
                    .filter(|id| snowflake(id))
                {
                    body["message_reference"] = json!({"message_id":id,"fail_if_not_exists":false});
                }
            }
            let attachment = file.as_ref().filter(|_| i == 0);
            let method = if edit.is_some() {
                Method::PATCH
            } else {
                Method::POST
            };
            let response = self
                .api
                .request(method, &path, Some(&token), |r| {
                    if let Some((name, bytes)) = attachment {
                        let part =
                            multipart::Part::stream_with_length(bytes.clone(), bytes.len() as u64)
                                .file_name(name.clone());
                        r.multipart(
                            multipart::Form::new()
                                .text("payload_json", body.to_string())
                                .part("files[0]", part),
                        )
                    } else {
                        r.json(&body)
                    }
                })
                .await?;
            let id = response["id"]
                .as_str()
                .filter(|id| snowflake(id) && edit.is_none_or(|mid| *id == mid))
                .ok_or_else(|| ImError::Protocol("Discord did not confirm message ID".into()))?;
            if response["channel_id"] != leaf
                || (attachment.is_some()
                    && !response["attachments"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty()))
            {
                return Err(ImError::Protocol(
                    "Discord did not confirm delivery to target".into(),
                ));
            }
            receipt = Some(DeliveryReceipt {
                message_id: id.into(),
                sent_at: Utc::now(),
            });
        }
        receipt.ok_or_else(|| ImError::Protocol("Empty Discord message".into()))
    }
}
