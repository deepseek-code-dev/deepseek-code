//! The listeners only collect references. Do not dereference even a file ID
//! until the hub has checked the sender, group policy and replay key.
use crate::channel::{Attachment, AttachmentKind, InboundMessage};
use crate::i18n::t;
use crate::state::ImStateStore;
use reqwest::{Client, RequestBuilder, Response, Url};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tokio::time::timeout;

#[cfg(test)]
mod tests;

pub(crate) const MAX_FILES: usize = 10;
/// Files may have any size that leaves this much free on the disk.
const DISK_RESERVE: u64 = 1024 * 1024 * 1024;
const DISK_CHECK: u64 = 16 * 1024 * 1024;
/// A download may take long, but not stand still.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Files worth telling the sender about, as nothing else happens meanwhile.
const SLOW_SIZE: u64 = 20 * 1024 * 1024;

#[derive(Clone)]
pub(crate) enum Source {
    Telegram(String),
    Slack { id: String, url: Option<String> },
    Discord(String),
    Qq(String),
}

/// An in-memory reference, never part of a saved message or a diagnostic.
#[derive(Clone)]
pub struct RemoteFile {
    pub(crate) source: Source,
    pub(crate) name: String,
    pub(crate) mime: Option<String>,
    pub(crate) size: Option<u64>,
    pub(crate) kind: AttachmentKind,
}

impl std::fmt::Debug for RemoteFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteFile")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl RemoteFile {
    pub(crate) fn from_metadata(
        source: Source,
        name: Option<&str>,
        mime: Option<&str>,
        size: Option<u64>,
    ) -> Self {
        let mime = mime
            .and_then(|m| m.split(';').next())
            .map(|m| m.trim().to_ascii_lowercase());
        let name = name.unwrap_or_default();
        let kind = match mime.as_deref().and_then(|m| m.split('/').next()) {
            Some("image") => AttachmentKind::Image,
            Some("audio") | Some("voice") => AttachmentKind::Audio,
            Some("video") => AttachmentKind::Video,
            _ => AttachmentKind::from_path(name.as_ref()),
        };
        Self {
            source,
            name: name.into(),
            mime,
            size,
            kind,
        }
    }
}

/// A note to send before files that take a while to fetch.
pub(crate) fn slow_notice(files: &[RemoteFile]) -> Option<String> {
    // Telegram refuses larger files at once.
    let sized: Vec<_> = files
        .iter()
        .take(MAX_FILES)
        .filter(|file| !matches!(file.source, Source::Telegram(_)))
        .filter_map(|file| Some((file, file.size?)))
        .collect();
    let size = sized.iter().fold(0u64, |sum, (_, size)| sum.saturating_add(*size));
    (size > SLOW_SIZE).then(|| {
        let mib = size.div_ceil(1024 * 1024);
        let names: Vec<_> = sized
            .iter()
            .filter(|(file, _)| !file.name.is_empty())
            .map(|(file, _)| sanitize_filename(&file.name))
            .collect();
        let names = names.join(", ");
        let gap = if names.is_empty() { "" } else { " " };
        crate::tf!(
            "📥 Downloading{gap}{names} ({mib} MiB). This can take a few minutes; I'll tell you when it has arrived.",
            "📥 正在下载{gap}{names}（{mib} MiB），可能需要几分钟，收完后会告诉你。"
        )
    })
}

/// Also used by WeChat. Treat both path separators as separators on every OS.
pub(crate) fn sanitize_filename(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim_matches('.');
    let mut clean = String::new();
    for c in base.chars() {
        if clean.len() + c.len_utf8() > 160 {
            break;
        }
        clean.push(if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
            c
        } else {
            '_'
        });
    }
    if clean.is_empty() {
        "attachment.bin".into()
    } else {
        clean
    }
}

// No raw response bodies, signed links or reqwest errors may reach a caller.
#[derive(Debug, PartialEq)]
enum Failure {
    NoSpace,
    TelegramLimit,
    Expired,
    Refused,
    SlackAccess,
    Invalid,
    Interrupted,
    TimedOut,
    Storage,
}

impl Failure {
    fn reason(&self) -> &'static str {
        match self {
            Self::NoSpace => t(
                "not enough disk space on the computer running dcl",
                "运行 dcl 的电脑磁盘空间不足",
            ),
            Self::TelegramLimit => t(
                "Telegram lets bots download at most 20 MB; send a download link or split it",
                "过大，Telegram 只允许机器人下载 20 MB 以内的文件，请发送下载链接或分卷",
            ),
            Self::Expired => t(
                "missing or expired; resend it",
                "文件不存在或已过期，请重新发送",
            ),
            Self::Refused => t("platform denied the download", "平台拒绝下载"),
            Self::SlackAccess => t(
                "Slack denied access; check files:read and reinstall the app",
                "Slack 拒绝访问，请检查 files:read 权限并重新授权",
            ),
            Self::Invalid => t(
                "invalid file reference or unsafe redirect",
                "文件地址无效或存在不安全的跳转",
            ),
            Self::Interrupted => t(
                "download incomplete; resend it",
                "下载中断或文件不完整，请重新发送",
            ),
            Self::TimedOut => t("download timed out", "下载超时"),
            Self::Storage => t("could not save the file", "无法保存文件"),
        }
    }
}

type Result<T> = std::result::Result<T, Failure>;

/// Keeps files in `<directory>/<session>/attachments`.
pub(crate) struct Inbox {
    directory: PathBuf,
    slots: Semaphore,
    #[cfg(test)]
    room: Option<u64>,
    #[cfg(test)]
    pub(crate) mock_origin: Option<Url>,
}

impl Inbox {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            slots: Semaphore::new(4),
            #[cfg(test)]
            room: None,
            #[cfg(test)]
            mock_origin: None,
        }
    }

    /// Preserve the caption and successful siblings even on a partial failure.
    pub(crate) async fn receive(
        &self,
        state: &ImStateStore,
        session: &str,
        msg: &mut InboundMessage,
        files: Vec<RemoteFile>,
    ) -> Option<String> {
        // Never closed, and every download ends once its data stops coming.
        let _permit = self.slots.acquire().await;
        let Ok(client) = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .build()
        else {
            return Some(t("Could not start attachment download.", "无法启动附件下载。").into());
        };
        let target = &msg.target;
        let token = state
            .read(|s| {
                let key = ImStateStore::account_key(&target.channel_id, &target.account_id);
                s.accounts.get(&key)?.data["bot_token"]
                    .as_str()
                    .map(str::to_owned)
            })
            .await;
        let folder = self.directory.join(sanitize_filename(session)).join("attachments");
        let mut failures = Vec::new();
        if files.len() > MAX_FILES {
            failures.push(
                t(
                    "only the first 10 files can be received",
                    "仅接收前 10 个附件，其余未下载",
                )
                .to_owned(),
            );
        }
        for (i, file) in files.into_iter().take(MAX_FILES).enumerate() {
            let download = self.download(
                &client,
                &target.channel_id,
                token.as_deref(),
                file,
                &folder,
            );
            match download.await {
                Ok(attachment) => msg.attachments.push(attachment),
                Err(reason) => failures.push(format!("#{}: {}", i + 1, reason.reason())),
            }
        }
        (!failures.is_empty()).then(|| {
            format!(
                "{}{}",
                t("Attachment error: ", "附件接收失败："),
                failures.join("; ")
            )
        })
    }

    fn check_room(&self, size: u64) -> Result<()> {
        // The folder itself may not exist yet.
        let free = self.directory.ancestors().find_map(deepseek_code_foundation::fs::free_space);
        #[cfg(test)]
        let free = self.room.or(free);
        match free {
            Some(free) if free < size.saturating_add(DISK_RESERVE) => Err(Failure::NoSpace),
            _ => Ok(()),
        }
    }

    // Only tests replace the origin, after the same production URL validation.
    fn endpoint(&self, url: Url) -> Url {
        #[cfg(test)]
        if let Some(origin) = &self.mock_origin {
            let mut local = origin.clone();
            local.set_path(url.path());
            local.set_query(url.query());
            return local;
        }
        url
    }

    async fn telegram_file(
        &self,
        client: &Client,
        token: &str,
        id: &str,
    ) -> Result<(Url, Option<u64>)> {
        if id.is_empty() {
            return Err(Failure::Invalid);
        }
        let api = Url::parse(&format!("https://api.telegram.org/bot{token}/getFile"))
            .map_err(|_| Failure::Invalid)?;
        let response = client
            .post(self.endpoint(api))
            .json(&json!({"file_id":id}))
            .send()
            .await
            .map_err(|_| Failure::Interrupted)?;
        // getFile returns a structured Bot API error with HTTP 400
        // both for expired IDs and for files over the download limit.
        let bad_request = response.status().as_u16() == 400;
        let data = metadata(if bad_request {
            response
        } else {
            check_status(response)?
        })
        .await?;
        if bad_request || data["ok"] != true {
            return Err(match data["error_code"].as_u64() {
                Some(400)
                    if data["description"]
                        .as_str()
                        .is_some_and(|s| s.contains("too big")) =>
                {
                    Failure::TelegramLimit
                }
                Some(400 | 404) => Failure::Expired,
                _ => Failure::Refused,
            });
        }
        let result = &data["result"];
        let path = result["file_path"].as_str().ok_or(Failure::Invalid)?;
        if !path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        }) {
            return Err(Failure::Invalid);
        }
        let url = Url::parse(&format!("https://api.telegram.org/file/bot{token}/{path}"))
            .map_err(|_| Failure::Invalid)?;
        Ok((url, result["file_size"].as_u64()))
    }

    async fn slack_info(&self, client: &Client, token: &str, id: &str) -> Result<Value> {
        if id.is_empty() {
            return Err(Failure::SlackAccess);
        }
        let api = Url::parse("https://slack.com/api/files.info").unwrap();
        let response = send(
            client
                .get(self.endpoint(api))
                .query(&[("file", id)])
                .bearer_auth(token),
        )
        .await
        .map_err(|err| match err {
            Failure::Refused => Failure::SlackAccess,
            other => other,
        })?;
        let mut data = metadata(response).await?;
        if data["ok"] != true {
            return Err(if data["error"] == "file_not_found" {
                Failure::Expired
            } else {
                Failure::SlackAccess
            });
        }
        let info = data["file"].take();
        if info["id"].as_str() != Some(id) {
            return Err(Failure::Invalid);
        }
        Ok(info)
    }

    async fn download(
        &self,
        client: &Client,
        channel: &str,
        token: Option<&str>,
        mut file: RemoteFile,
        folder: &Path,
    ) -> Result<Attachment> {
        let token = token.filter(|v| !v.is_empty());
        let request = match (channel, &file.source) {
            ("telegram", Source::Telegram(id)) => {
                let (url, size) = self
                    .telegram_file(client, token.ok_or(Failure::Refused)?, id)
                    .await?;
                file.size = size.or(file.size);
                client.get(self.endpoint(url))
            }
            ("slack", Source::Slack { id, url }) => {
                let token = token.ok_or(Failure::SlackAccess)?;
                let url = if let Some(url) = url {
                    slack_url(url)?
                } else {
                    let info = self.slack_info(client, token, id).await?;
                    let url = info["url_private_download"]
                        .as_str()
                        .filter(|u| !u.is_empty())
                        .or_else(|| info["url_private"].as_str())
                        .ok_or(Failure::SlackAccess)?;
                    let url = slack_url(url)?;
                    file = RemoteFile::from_metadata(
                        file.source,
                        info["name"].as_str().or(Some(&file.name)),
                        info["mimetype"].as_str().or(file.mime.as_deref()),
                        info["size"].as_u64().or(file.size),
                    );
                    url
                };
                client.get(self.endpoint(url)).bearer_auth(token)
            }
            ("discord", Source::Discord(raw)) => {
                // Signed attachment links authorize the download, never send Bot credentials.
                let url = https_url(raw)?;
                if url.host_str() != Some("cdn.discordapp.com") || !url.path().starts_with("/attachments/") {
                    return Err(Failure::Invalid);
                }
                client.get(self.endpoint(url))
            }
            ("qq", Source::Qq(url)) => client.get(self.endpoint(qq_url(url)?)),
            _ => return Err(Failure::Invalid),
        };
        self.check_room(file.size.unwrap_or(0))?;
        let response = send(request).await.map_err(|err| match (channel, err) {
            ("slack", Failure::Refused) => Failure::SlackAccess,
            (_, other) => other,
        })?;
        self.save(response, file, folder).await
    }

    async fn save(
        &self,
        mut response: Response,
        file: RemoteFile,
        folder: &Path,
    ) -> Result<Attachment> {
        self.check_room(response.content_length().unwrap_or(0))?;
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if content_type.to_ascii_lowercase().starts_with("text/html")
            && file.mime.as_deref() != Some("text/html")
        {
            return Err(Failure::Refused);
        }

        // Don't write through a link in data/im/<session>/attachments. The
        // runtime's read grant is anchored below the real data root too.
        if folder.ancestors().take(4).any(|p| p.is_symlink()) {
            return Err(Failure::Storage);
        }
        tokio::fs::create_dir_all(folder)
            .await
            .map_err(|_| Failure::Storage)?;
        let directory = folder
            .canonicalize()
            .map_err(|_| Failure::Storage)?;
        // Private temporary file, automatically removed on error, timeout or cancellation.
        let (handle, temp) = tempfile::NamedTempFile::new_in(&directory)
            .map_err(|_| Failure::Storage)?
            .into_parts();
        let mut out = tokio::fs::File::from_std(handle);
        let (mut received, mut next_check) = (0, 0);
        while let Some(chunk) = timeout(IDLE_TIMEOUT, response.chunk())
            .await
            .map_err(|_| Failure::TimedOut)?
            .map_err(|_| Failure::Interrupted)?
        {
            received += chunk.len() as u64;
            if received > next_check {
                // Other files arrive and fill the disk too.
                self.check_room(chunk.len() as u64)?;
                next_check = received + DISK_CHECK;
            }
            out.write_all(&chunk).await.map_err(|_| Failure::Storage)?;
        }
        if received == 0 || file.size.is_some_and(|n| n != received) {
            return Err(Failure::Interrupted);
        }
        out.flush().await.map_err(|_| Failure::Storage)?;
        drop(out);
        let filename = sanitize_filename(&file.name);
        let path = directory.join(format!("{}-{filename}", uuid::Uuid::new_v4().simple()));
        temp.persist_noclobber(&path)
            .map_err(|_| Failure::Storage)?;
        Ok(Attachment {
            kind: file.kind,
            path,
            filename,
            mime_type: file.mime,
            transcript: None,
        })
    }
}

fn https_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| Failure::Invalid)?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(Failure::Invalid);
    }
    Ok(url)
}

fn slack_url(raw: &str) -> Result<Url> {
    let url = https_url(raw)?;
    if url.host_str() != Some("files.slack.com") || !url.path().starts_with("/files-pri/") {
        return Err(Failure::Invalid);
    }
    Ok(url)
}

fn qq_url(raw: &str) -> Result<Url> {
    let url = if raw.starts_with("//") {
        https_url(&format!("https:{raw}"))?
    } else {
        https_url(raw)?
    };
    let host = url.host_str().ok_or(Failure::Invalid)?;
    if matches!(
        host,
        "multimedia.nt.qq.com"
            | "multimedia.nt.qq.com.cn"
            | "groupfile.qq.com"
            | "grouptalk.c2c.qq.com"
    ) || host.ends_with(".qpic.cn")
        || host.ends_with(".file.qq.com")
        || host.ends_with(".qfile.qq.com")
    {
        Ok(url)
    } else {
        Err(Failure::Invalid)
    }
}

async fn send(request: RequestBuilder) -> Result<Response> {
    let response = timeout(IDLE_TIMEOUT, request.send())
        .await
        .map_err(|_| Failure::TimedOut)?
        .map_err(|_| Failure::Interrupted)?;
    check_status(response)
}

fn check_status(response: Response) -> Result<Response> {
    match response.status().as_u16() {
        200 => Ok(response),
        300..=399 => Err(Failure::Invalid),
        404 | 410 => Err(Failure::Expired),
        _ => Err(Failure::Refused),
    }
}

async fn metadata(mut response: Response) -> Result<Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Interrupted)? {
        if bytes.len() + chunk.len() > 512 * 1024 {
            return Err(Failure::Invalid);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Failure::Invalid)
}
