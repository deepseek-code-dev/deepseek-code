//! Lark and Feishu IM v1: upload resources, then send their keys to the chat.
mod duration;

use super::FeishuChannel;
use crate::channel::{Attachment, ChatTarget, DeliveryReceipt};
use crate::{ImError, ImResult};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use chrono::Utc;
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
pub(super) const MAX_FILE_BYTES: u64 = 30 * 1024 * 1024;

// Without image_key Lark can accept a video but return `nonsupport` to the
// recipient. A built-in 320x180 filmstrip avoids a runtime video decoder.
const VIDEO_COVER_PNG: &str = concat!(
    "iVBORw0KGgoAAAANSUhEUgAAAUAAAAC0AgMAAACYih2CAAAACVBMVEURGyokO1GTsMYiLp25AAAA",
    "dElEQVR42u3boQ0AIAxFQTT7sR+6U5KgsIQK0twf4Fx5itbsfT1ipkrAX8GRMODH4F4KeA4IvAPd",
    "MhCoKd5DoKYAgUBNAWoKEAjUFKCmuGUgUFOAQE0BAjXFewjUFCAQqClATQECgZoC1BS3XBr0x6c4",
    "aK9bPV3Lsrkq7KkAAAAASUVORK5CYII="
);

// Upload type and message type are distinct. Do not label an arbitrary
// audio/video file as Opus/MP4: preserve the original as a downloadable file.
fn upload_types(filename: &str, size: u64) -> ImResult<(&'static str, &'static str)> {
    if size == 0 || size > MAX_FILE_BYTES {
        return Err(ImError::Protocol(format!(
            "invalid attachment size {size} bytes; expected 1..={MAX_FILE_BYTES}"
        )));
    }
    let ext = Path::new(filename)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    Ok(match ext.as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "tif" | "tiff" | "bmp" | "ico"
            if size <= MAX_IMAGE_BYTES =>
        {
            ("message", "image")
        }
        "opus" => ("opus", "audio"),
        "mp4" => ("mp4", "media"),
        "pdf" => ("pdf", "file"),
        "doc" => ("doc", "file"),
        "xls" => ("xls", "file"),
        "ppt" => ("ppt", "file"),
        _ => ("stream", "file"),
    })
}

impl FeishuChannel {
    pub(super) async fn upload(
        &self,
        token: &str,
        attachment: &Attachment,
    ) -> ImResult<(&'static str, String)> {
        let filename = &attachment.filename;
        if filename.trim().is_empty() || filename.contains(['\r', '\n', '\0']) {
            return Err(ImError::Protocol("invalid attachment filename".into()));
        }
        let mut file = tokio::fs::File::open(&attachment.path).await?;
        let meta = file.metadata().await?;
        if !meta.is_file() {
            return Err(ImError::Protocol("attachment is not a regular file".into()));
        }
        let len = meta.len();
        let (upload_type, msg_type) = upload_types(filename, len)?;
        let duration = duration::milliseconds(&mut file, upload_type, len).await?;
        let stream = reqwest::Body::wrap_stream(ReaderStream::new(file.take(len)));
        let part = Part::stream_with_length(stream, len)
            .file_name(filename.clone())
            .mime_str("application/octet-stream")
            .map_err(|e| ImError::Protocol(e.to_string()))?;
        let content = if msg_type == "image" {
            json!({"image_key": self.upload_image(token, part).await?})
        } else {
            let mut form = Form::new()
                .text("file_type", upload_type)
                .text("file_name", filename.clone());
            if let Some(ms) = duration {
                form = form.text("duration", ms.to_string());
            }
            let request = self
                .client
                .post(format!("{}/im/v1/files", self.api_base))
                .timeout(Duration::from_secs(120))
                .multipart(form.part("file", part));
            let file_key = self.request_key(request, token, "file_key").await?;
            if msg_type == "media" {
                let cover = BASE64
                    .decode(VIDEO_COVER_PNG)
                    .map_err(|e| ImError::Protocol(format!("invalid video cover: {e}")))?;
                let part = Part::bytes(cover).file_name("cover.png");
                let image_key = self.upload_image(token, part).await?;
                json!({"file_key": file_key, "image_key": image_key})
            } else {
                json!({"file_key": file_key})
            }
        };
        Ok((msg_type, content.to_string()))
    }

    async fn upload_image(&self, token: &str, part: Part) -> ImResult<String> {
        let form = Form::new()
            .text("image_type", "message")
            .part("image", part);
        let request = self
            .client
            .post(format!("{}/im/v1/images", self.api_base))
            .timeout(Duration::from_secs(120))
            .multipart(form);
        self.request_key(request, token, "image_key").await
    }

    pub(super) async fn post_message(
        &self,
        target: &ChatTarget,
        token: &str,
        msg_type: &str,
        content: &str,
    ) -> ImResult<DeliveryReceipt> {
        let mut body = json!({"msg_type": msg_type, "content": content});
        let endpoint = if let Some(root) = &target.thread_id {
            // parse_webhook_event stores the root message ID, not an omt_ ID.
            if !root.starts_with("om_")
                || !root.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(ImError::Protocol("invalid thread root message ID".into()));
            }
            body["reply_in_thread"] = json!(true);
            format!("{}/im/v1/messages/{root}/reply", self.api_base)
        } else {
            body["receive_id"] = json!(target.chat_id);
            format!("{}/im/v1/messages?receive_id_type=chat_id", self.api_base)
        };
        let request = self.client.post(endpoint).json(&body);
        Ok(DeliveryReceipt {
            message_id: self.request_key(request, token, "message_id").await?,
            sent_at: Utc::now(),
        })
    }

    async fn request_key(
        &self,
        request: reqwest::RequestBuilder,
        token: &str,
        key: &str,
    ) -> ImResult<String> {
        let action = if key == "message_id" {
            "send"
        } else {
            "upload"
        };
        let response =
            request.bearer_auth(token).send().await.map_err(|e| {
                ImError::Transport(format!("{} {action} failed: {e}", self.channel_id))
            })?;
        let status = response.status();
        let body: Value = response.json().await.map_err(|e| {
            ImError::Protocol(format!("{} {action} HTTP {status}: {e}", self.channel_id))
        })?;
        if !status.is_success() || body["code"].as_i64() != Some(0) {
            let reason = body["msg"]
                .as_str()
                .unwrap_or("unknown")
                .replace(token, "[redacted]");
            return Err(ImError::Protocol(format!(
                "{} {action} refused (HTTP {status}, code={}): {reason}",
                self.channel_id, body["code"]
            )));
        }
        body["data"][key]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| ImError::Protocol(format!("{} {action} missing {key}", self.channel_id)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_cover_is_a_widescreen_png() {
        let png = BASE64.decode(VIDEO_COVER_PNG).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..20], &320u32.to_be_bytes());
        assert_eq!(&png[20..24], &180u32.to_be_bytes());
        assert!(png.ends_with(b"IEND\xaeB`\x82"));
    }

    #[test]
    fn upload_types_preserve_files_without_native_playback() {
        for (filename, expected) in [
            ("照片.JpG", ("message", "image")),
            ("video.mp4", ("mp4", "media")),
            ("voice.opus", ("opus", "audio")),
            ("song.mp3", ("stream", "file")),
            ("video.mov", ("stream", "file")),
            ("report.pdf", ("pdf", "file")),
            ("note.doc", ("doc", "file")),
            ("sheet.xls", ("xls", "file")),
            ("slides.ppt", ("ppt", "file")),
            ("附件.zip", ("stream", "file")),
        ] {
            assert_eq!(upload_types(filename, 1).unwrap(), expected, "{filename}");
        }
    }

    #[test]
    fn upload_size_limits_and_large_images_as_files() {
        assert!(upload_types("empty", 0).is_err());
        assert_eq!(upload_types("a.png", MAX_IMAGE_BYTES).unwrap().1, "image");
        assert_eq!(
            upload_types("a.png", MAX_IMAGE_BYTES + 1).unwrap().1,
            "file"
        );
        assert!(upload_types("a.zip", MAX_FILE_BYTES).is_ok());
        assert!(upload_types("a.zip", MAX_FILE_BYTES + 1).is_err());
    }
}
