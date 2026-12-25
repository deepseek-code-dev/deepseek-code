//! QQ v2 local media upload. Uploads are scoped to the recipient and never send a message.
use super::{QqAccount, QqChannel};
use crate::channel::Attachment;
use crate::{ImError, ImResult};
use base64::{engine::general_purpose::STANDARD, Engine};
use md5::{Digest, Md5};
use reqwest::Url;
use serde_json::{json, Value};
use sha1::Sha1;
use std::path::Path;
use std::time::Duration;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const MIB: u64 = 1024 * 1024;
pub(super) const MAX_FILE_BYTES: u64 = 200 * MIB;
// Keep the complete Base64 request below the platform's 5 MB direct-upload limit.
const DIRECT_LIMIT: u64 = 3 * MIB;
const PREFIX_BYTES: u64 = 10_002_432;

pub(super) struct Upload<'a> {
    file: File,
    name: &'a str,
    len: u64,
    kind: u8,
}

impl<'a> Upload<'a> {
    pub(super) async fn open(attachment: &'a Attachment) -> ImResult<Self> {
        let name = attachment.filename.as_str();
        if name.trim().is_empty() || name.contains(['\r', '\n', '\0', '/', '\\']) {
            return Err(ImError::Protocol("qq: invalid filename".into()));
        }
        let file = File::open(&attachment.path).await?;
        let meta = file.metadata().await?;
        let len = meta.len();
        if !meta.is_file() || !(1..=MAX_FILE_BYTES).contains(&len) {
            return Err(ImError::Protocol(
                "qq requires a non-empty regular file up to 200 MiB".into(),
            ));
        }
        let ext = Path::new(name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let kind = match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" if len <= 20 * MIB => 1,
            "mp4" if len <= 30 * MIB => 2,
            "silk" | "mp3" | "wav" | "ogg" if len <= 20 * MIB => 3,
            _ => 4,
        };
        Ok(Self {
            file,
            name,
            len,
            kind,
        })
    }

    // Compatibility checksums required by upload_prepare, not authentication.
    async fn prepare(&mut self) -> ImResult<Value> {
        let mut md5 = Md5::new();
        let mut prefix = Md5::new();
        let mut sha1 = Sha1::new();
        let mut buf = vec![0; 128 * 1024];
        let mut pos = 0;
        while pos < self.len {
            let n = (self.len - pos).min(buf.len() as u64) as usize;
            let block = &mut buf[..n];
            self.file.read_exact(block).await?;
            md5.update(&*block);
            sha1.update(&*block);
            prefix.update(&block[..n.min(PREFIX_BYTES.saturating_sub(pos) as usize)]);
            pos += n as u64;
        }
        self.file.rewind().await?;
        Ok(json!({
            "file_name":self.name, "file_type":self.kind, "file_size":self.len.to_string(),
            "md5":hex::encode(md5.finalize()), "sha1":hex::encode(sha1.finalize()),
            "md5_10m":hex::encode(prefix.finalize()),
        }))
    }
}

fn size(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn part_url(raw: &str) -> ImResult<Url> {
    let invalid = || ImError::Protocol("qq: untrusted part URL".into());
    let url = Url::parse(raw).map_err(|_| invalid())?;
    let host = url.host_str().unwrap_or_default();
    let trusted = url.scheme() == "https"
        && url.port().is_none()
        && (host.ends_with(".myqcloud.com") || host.ends_with(".qq.com"));
    #[cfg(test)]
    let trusted = trusted || (url.scheme() == "http" && host == "127.0.0.1");
    if !trusted || !url.username().is_empty() || url.password().is_some() {
        return Err(invalid());
    }
    Ok(url)
}

impl QqChannel {
    async fn upload_call(
        &self,
        account: &QqAccount,
        base: &str,
        method: &str,
        body: &Value,
    ) -> ImResult<Value> {
        let token = self.token(account).await?;
        let response = self
            .client
            .post(format!("{base}/{method}"))
            .header("Authorization", format!("QQBot {token}"))
            .timeout(Duration::from_secs(90))
            .json(body)
            .send()
            .await
            .map_err(|e| ImError::Transport(format!("qq {method} failed: {}", e.without_url())))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|_| ImError::Transport(format!("qq {method}: incomplete response")))?;
        let value: Value = if method == "upload_part_finish" && bytes.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&bytes).map_err(|_| {
                ImError::Protocol(format!("qq {method} HTTP {status}: invalid JSON"))
            })?
        };
        if !status.is_success() || !value.is_object() || value.get("code").is_some_and(|v| v != 0) {
            return Err(ImError::Protocol(format!(
                "qq {method} refused (HTTP {status}, code={:?})",
                value["code"].as_i64()
            )));
        }
        Ok(value)
    }

    pub(super) async fn upload_file(
        &self,
        account: &QqAccount,
        base: &str,
        mut upload: Upload<'_>,
    ) -> ImResult<String> {
        let mut body =
            json!({"file_type":upload.kind, "file_name":upload.name, "srv_send_msg":false});
        if upload.len <= DIRECT_LIMIT {
            let mut bytes = vec![0; upload.len as usize];
            upload.file.read_exact(&mut bytes).await?;
            body["file_data"] = Value::String(STANDARD.encode(bytes));
        } else {
            let metadata = upload.prepare().await?;
            let plan = self
                .upload_call(account, base, "upload_prepare", &metadata)
                .await?;
            let invalid = || ImError::Protocol("qq: invalid upload plan".into());
            let id = plan["upload_id"]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(invalid)?;
            let block = size(&plan["block_size"])
                .filter(|n| (1..=32 * MIB).contains(n))
                .ok_or_else(invalid)?;
            let parts = plan["parts"]
                .as_array()
                .filter(|p| p.len() as u64 == upload.len.div_ceil(block))
                .ok_or_else(invalid)?;
            // Validate the whole plan before transmitting bytes to any signed URL.
            let mut urls = Vec::with_capacity(parts.len());
            for (i, part) in parts.iter().enumerate() {
                let len = block.min(upload.len - i as u64 * block);
                if part["index"].as_u64() != Some(i as u64)
                    || part.get("block_size").is_some_and(|n| size(n) != Some(len))
                {
                    return Err(invalid());
                }
                urls.push((
                    part_url(part["presigned_url"].as_str().ok_or_else(invalid)?)?,
                    len,
                ));
            }
            let mut actual = Sha1::new();
            for (index, (url, len)) in urls.into_iter().enumerate() {
                let mut bytes = vec![0; len as usize];
                upload.file.read_exact(&mut bytes).await?;
                actual.update(&bytes);
                let md5 = hex::encode(Md5::digest(&bytes));
                // Do not forward QQBot auth or follow redirects on signed PUTs.
                let response = self
                    .client
                    .put(url)
                    .timeout(Duration::from_secs(180))
                    .body(bytes)
                    .send()
                    .await
                    .map_err(|e| {
                        ImError::Transport(format!("qq part upload failed: {}", e.without_url()))
                    })?;
                if !response.status().is_success() {
                    return Err(ImError::Protocol(format!(
                        "qq part upload HTTP {}",
                        response.status()
                    )));
                }
                let ack = json!({"upload_id":id,"part_index":index,"block_size":len.to_string(),"md5":md5});
                self.upload_call(account, base, "upload_part_finish", &ack)
                    .await?;
            }
            if metadata["sha1"] != hex::encode(actual.finalize()) {
                return Err(ImError::Protocol(
                    "qq: attachment changed during upload".into(),
                ));
            }
            body["upload_id"] = json!(id);
        }
        let result = self.upload_call(account, base, "files", &body).await?;
        result["file_info"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| ImError::Protocol("qq: missing file_info".into()))
    }
}
