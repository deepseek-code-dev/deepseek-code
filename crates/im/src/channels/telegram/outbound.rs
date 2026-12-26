use crate::channel::{Attachment, ChatTarget, DeliveryReceipt, OutboundMessage};
use crate::channels::media;
use crate::{ImError, ImResult};
use chrono::Utc;
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

pub(super) const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_PHOTO_BYTES: u64 = 10 * 1024 * 1024;

async fn upload(file: &Attachment) -> ImResult<(&'static str, Form)> {
    let name = &file.filename;
    if name.trim().is_empty() || name.contains(['\r', '\n', '\0', '/', '\\']) {
        return Err(ImError::Protocol("invalid telegram filename".into()));
    }
    let mut input = File::open(&file.path).await?;
    let meta = input.metadata().await?;
    let len = meta.len();
    if !meta.is_file() || !(1..=MAX_FILE_BYTES).contains(&len) {
        return Err(ImError::Protocol(
            "telegram requires a non-empty regular file up to 50 MiB".into(),
        ));
    }

    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut form = Form::new();
    let mut filename = name.clone();
    // The Bot API accepts Opus, not Vorbis, as an Ogg voice note.
    let voice_ms = if matches!(ext.as_str(), "ogg" | "opus") {
        media::milliseconds(&mut input, "opus", len).await?
    } else {
        None
    };
    let (method, field, mime) = if let Some(ms) = voice_ms {
        if ext == "opus" {
            filename = format!("{}.ogg", &name[..name.len() - 5]);
        }
        form = form.text("duration", ms.div_ceil(1000).to_string());
        ("sendVoice", "voice", "audio/ogg")
    } else {
        match ext.as_str() {
            "jpg" | "jpeg" if len <= MAX_PHOTO_BYTES => ("sendPhoto", "photo", "image/jpeg"),
            "png" if len <= MAX_PHOTO_BYTES => ("sendPhoto", "photo", "image/png"),
            "gif" => ("sendAnimation", "animation", "image/gif"),
            "mp4" => ("sendVideo", "video", "video/mp4"),
            "mp3" => ("sendAudio", "audio", "audio/mpeg"),
            "m4a" => ("sendAudio", "audio", "audio/mp4"),
            _ => ("sendDocument", "document", "application/octet-stream"),
        }
    };
    let body = reqwest::Body::wrap_stream(ReaderStream::new(input.take(len)));
    let part = Part::stream_with_length(body, len)
        .file_name(filename)
        .mime_str(mime)
        .map_err(|e| ImError::Protocol(e.to_string()))?;
    Ok((method, form.part(field, part)))
}

pub(super) async fn send(
    client: &reqwest::Client,
    base: &str,
    target: &ChatTarget,
    msg: OutboundMessage,
) -> ImResult<DeliveryReceipt> {
    let mut fields = json!({"chat_id": target.chat_id});
    if let Some(tid) = &target.thread_id {
        let id = tid
            .parse::<i64>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| ImError::Protocol("invalid telegram thread_id".into()))?;
        fields["message_thread_id"] = json!(id);
    }
    if !msg.buttons.is_empty() {
        let row: Vec<Value> = msg
            .buttons
            .iter()
            .map(|b| json!({"text": b.label, "callback_data": b.callback_data}))
            .collect();
        fields["reply_markup"] = json!({"inline_keyboard": [row]});
    }

    let file = match msg.attachments.as_slice() {
        [] => None,
        [file] => Some(file),
        _ => {
            return Err(ImError::Protocol(
                "telegram accepts one attachment per message".into(),
            ))
        }
    };
    let mut parts = prepare(&msg).into_iter();
    let first = parts
        .next()
        .ok_or_else(|| ImError::Protocol("empty telegram message".into()))?;
    if file.is_some() && (parts.len() > 0 || first.text.encode_utf16().count() > 1024) {
        return Err(ImError::Protocol(
            "telegram attachment caption exceeds 1024 UTF-16 units".into(),
        ));
    }
    let mut receipt = deliver(client, base, fields.clone(), first, file).await?;
    fields.as_object_mut().unwrap().remove("reply_markup");
    for part in parts {
        receipt = deliver(client, base, fields.clone(), part, None).await?;
    }
    Ok(receipt)
}

fn prepare(msg: &OutboundMessage) -> Vec<OutboundMessage> {
    if msg.telegram_entities.is_some() || msg.text.trim().is_empty() {
        return vec![msg.clone()];
    }
    super::markdown::render(&msg.text, 4096)
}

pub(super) async fn edit(
    client: &reqwest::Client,
    base: &str,
    target: &ChatTarget,
    mid: i64,
    msg: OutboundMessage,
) -> ImResult<()> {
    let fields = json!({"chat_id":target.chat_id, "message_id":mid});
    let first = prepare(&msg)
        .into_iter()
        .next()
        .ok_or_else(|| ImError::Protocol("empty telegram edit".into()))?;
    deliver(client, base, fields, first, None).await?;
    Ok(())
}

async fn deliver(
    client: &reqwest::Client,
    base: &str,
    mut fields: Value,
    part: OutboundMessage,
    file: Option<&Attachment>,
) -> ImResult<DeliveryReceipt> {
    let (text, entities) = if file.is_some() {
        ("caption", "caption_entities")
    } else {
        ("text", "entities")
    };
    if !part.text.is_empty() {
        fields[text] = Value::String(part.text);
    }
    if let Some(styles) = part.telegram_entities.filter(|s| !s.is_empty()) {
        fields[entities] = Value::Array(styles);
    }
    let edit_id = fields["message_id"].as_i64();
    loop {
        let (method, req) = if let Some(file) = file {
            let (method, mut form) = upload(file).await?;
            for (key, value) in fields.as_object().unwrap() {
                let text = match value {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                form = form.text(key.clone(), text);
            }
            let req = client
                .post(format!("{base}{method}"))
                .timeout(Duration::from_secs(120))
                .multipart(form);
            (method, req)
        } else {
            let method = if edit_id.is_some() {
                "editMessageText"
            } else {
                "sendMessage"
            };
            (
                method,
                client
                    .post(format!("{base}{method}"))
                    .timeout(Duration::from_secs(15))
                    .json(&fields),
            )
        };

        // The token is part of the URL. Neither reqwest errors nor an echoed
        // response body may include it in a tool result or a log line.
        let response = req.send().await.map_err(|e| {
            ImError::Transport(format!("telegram {method} failed: {}", e.without_url()))
        })?;
        let status = response.status();
        let body: Value = response.json().await.map_err(|_| {
            ImError::Protocol(format!("telegram {method} HTTP {status}: invalid JSON"))
        })?;
        if !status.is_success() || body["ok"] != true {
            let code = body["error_code"]
                .as_u64()
                .unwrap_or(status.as_u16().into());
            if status == 400 && code == 400 && body["ok"] == false {
                let reason = body["description"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                // Only an explicit rejection is safe to replay. Removing the field
                // bounds this to one retry, including on a rebuilt multipart upload.
                if reason.contains("can't parse entities")
                    && fields.as_object_mut().unwrap().remove(entities).is_some()
                {
                    continue;
                }
                if let Some(id) = edit_id.filter(|_| reason.contains("message is not modified")) {
                    return Ok(DeliveryReceipt {
                        message_id: id.to_string(),
                        sent_at: Utc::now(),
                    });
                }
            }
            let retry = body["parameters"]["retry_after"]
                .as_u64()
                .map(|s| format!(", retry after {s}s"))
                .unwrap_or_default();
            return Err(ImError::Protocol(format!(
                "telegram {method} refused (HTTP {status}, code={code}{retry})"
            )));
        }
        let id = body["result"]["message_id"]
            .as_i64()
            .filter(|&n| n > 0)
            .ok_or_else(|| ImError::Protocol(format!("telegram {method} missing message_id")))?;
        return Ok(DeliveryReceipt {
            message_id: id.to_string(),
            sent_at: Utc::now(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::AttachmentKind;

    #[tokio::test]
    async fn larger_photos_use_document_before_any_network_request() {
        let dir = tempfile::tempdir().unwrap();
        let photo = Attachment {
            kind: AttachmentKind::Image,
            path: dir.path().join("photo.png"),
            filename: "photo.png".into(),
            mime_type: None,
            transcript: None,
        };
        let handle = std::fs::File::create(&photo.path).unwrap();
        handle.set_len(MAX_PHOTO_BYTES).unwrap();
        assert_eq!(upload(&photo).await.unwrap().0, "sendPhoto");
        handle.set_len(MAX_PHOTO_BYTES + 1).unwrap();
        assert_eq!(upload(&photo).await.unwrap().0, "sendDocument");
        handle.set_len(MAX_FILE_BYTES).unwrap();
        assert_eq!(upload(&photo).await.unwrap().0, "sendDocument");
    }
}
