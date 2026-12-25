//! Only Slack's Web API receives the bot token. The upload URL is itself a credential.
use super::{api_call, api_response, SlackChannel};
use crate::channel::{ChatTarget, DeliveryReceipt, OutboundMessage};
use crate::{ImError, ImResult};
use chrono::Utc;
use reqwest::{header, Url};
use serde_json::json;
use std::time::Duration;
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

pub(super) const MAX_FILE_BYTES: u64 = 1_000_000_000;

fn upload_url(raw: &str) -> ImResult<Url> {
    let invalid = || ImError::Protocol("slack: missing or untrusted upload URL".into());
    let url = Url::parse(raw).map_err(|_| invalid())?;
    let trusted = url.scheme() == "https"
        && url.host_str() == Some("files.slack.com")
        && url.port().is_none();
    #[cfg(test)]
    let trusted = trusted || (url.scheme() == "http" && url.host_str() == Some("127.0.0.1"));
    if !trusted || !url.username().is_empty() || url.password().is_some() {
        return Err(invalid());
    }
    Ok(url)
}

impl SlackChannel {
    pub(super) async fn send_file(
        &self,
        token: &str,
        target: &ChatTarget,
        msg: &OutboundMessage,
    ) -> ImResult<DeliveryReceipt> {
        let [file] = msg.attachments.as_slice() else {
            return Err(ImError::Protocol("slack: send one file at a time".into()));
        };
        if !msg.buttons.is_empty() {
            return Err(ImError::Protocol(
                "slack: files cannot carry buttons".into(),
            ));
        }
        let chat = &target.chat_id;
        if !chat.starts_with(['C', 'D', 'G'])
            || chat.len() < 2
            || !chat.bytes().all(|c| c.is_ascii_alphanumeric())
            || target
                .thread_id
                .as_deref()
                .is_some_and(|s| s.trim().is_empty())
        {
            return Err(ImError::Protocol("slack: invalid file destination".into()));
        }
        let name = &file.filename;
        if name.trim().is_empty() || name.contains(['\r', '\n', '\0', '/', '\\']) {
            return Err(ImError::Protocol("slack: invalid filename".into()));
        }
        let input = File::open(&file.path).await?;
        let meta = input.metadata().await?;
        let len = meta.len();
        if !meta.is_file() || !(1..=MAX_FILE_BYTES).contains(&len) {
            return Err(ImError::Protocol(
                "slack requires a non-empty regular file up to 1 GB".into(),
            ));
        }

        let method = "files.getUploadURLExternal";
        let request = self
            .client
            .post(format!("{}/{method}", self.api_base))
            .bearer_auth(token)
            .timeout(Duration::from_secs(15))
            .form(&[("filename", name.as_str()), ("length", &len.to_string())]);
        let slot = api_response(request, method).await?;
        let id = slot["file_id"]
            .as_str()
            .filter(|id| id.starts_with('F') && id.bytes().all(|c| c.is_ascii_alphanumeric()))
            .ok_or_else(|| ImError::Protocol("slack: missing file ID".into()))?;
        let url = upload_url(slot["upload_url"].as_str().unwrap_or_default())?;
        let response = self
            .client
            .post(url)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, len)
            .timeout(Duration::from_secs(600))
            .body(reqwest::Body::wrap_stream(ReaderStream::new(
                input.take(len),
            )))
            .send()
            .await
            .map_err(|e| ImError::Transport(format!("slack upload failed: {}", e.without_url())))?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(ImError::Protocol(format!(
                "slack upload failed: HTTP {}",
                response.status()
            )));
        }

        let mut body = json!({"files": [{"id": id, "title": name}], "channel_id": chat});
        if let Some(ts) = &target.thread_id {
            body["thread_ts"] = json!(ts);
        }
        if !msg.text.is_empty() {
            body["initial_comment"] = json!(msg.text);
        }
        let done = api_call(
            &self.client,
            &self.api_base,
            "files.completeUploadExternal",
            token,
            &body,
        )
        .await?;
        if done["files"][0]["id"].as_str() != Some(id) {
            return Err(ImError::Protocol("slack: unconfirmed file share".into()));
        }
        Ok(DeliveryReceipt {
            message_id: id.to_owned(),
            sent_at: Utc::now(),
        })
    }
}
