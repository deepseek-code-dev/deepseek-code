//! DingTalk uploads use the legacy media API. Robot messages use v1.0 templates.
use super::{request, DingTalkChannel, Template};
use crate::channel::Attachment;
use crate::channels::media;
use crate::{ImError, ImResult};
use reqwest::multipart::{Form, Part};
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

pub(super) const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_VOICE_BYTES: u64 = 2 * 1024 * 1024;

pub(super) struct Upload {
    part: Part,
    kind: Kind,
}

enum Kind {
    Image,
    Voice(u32),
    Video(u32),
    File { name: String, ext: String },
}

impl Kind {
    fn media_type(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Voice(_) => "voice",
            Self::Video(_) => "video",
            Self::File { .. } => "file",
        }
    }

    fn template(self, id: String, cover: Option<String>) -> ImResult<Template> {
        // Keep the raw media IDs, including any leading '@' or '$'. Only
        // sampleVideo takes seconds; sampleAudio expects milliseconds.
        Ok(match self {
            Self::Image => Template {
                key: "sampleImageMsg",
                params: json!({"photoURL": id}),
            },
            Self::Voice(ms) => Template {
                key: "sampleAudio",
                params: json!({"mediaId": id, "duration": ms.to_string()}),
            },
            Self::Video(ms) => {
                let cover = cover.ok_or_else(|| ImError::Protocol("missing video cover".into()))?;
                Template {
                    key: "sampleVideo",
                    params: json!({
                        "videoMediaId": id, "videoType": "mp4", "picMediaId": cover,
                        "duration": (ms / 1000).max(1).to_string(),
                    }),
                }
            }
            Self::File { name, ext } => Template {
                key: "sampleFile",
                params: json!({"mediaId": id, "fileName": name, "fileType": ext}),
            },
        })
    }
}

impl Upload {
    pub(super) async fn open(attachment: &Attachment) -> ImResult<Self> {
        let name = &attachment.filename;
        if name.trim().is_empty() || name.contains(['\r', '\n', '\0', '/', '\\']) {
            return Err(ImError::Protocol("invalid dingtalk filename".into()));
        }
        let mut file = File::open(&attachment.path).await?;
        let meta = file.metadata().await?;
        let len = meta.len();
        if !meta.is_file() || !(1..=MAX_FILE_BYTES).contains(&len) {
            return Err(ImError::Protocol(
                "dingtalk requires a non-empty regular file up to 20 MB".into(),
            ));
        }
        let ext = Path::new(name)
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut filename = name.clone();
        let (kind, mime) = match ext.as_str() {
            "png" => (Kind::Image, "image/png"),
            "jpg" | "jpeg" => (Kind::Image, "image/jpeg"),
            "bmp" => (Kind::Image, "image/bmp"),
            "gif" => (Kind::Image, "image/gif"),
            "mp4" => {
                let ms = media::milliseconds(&mut file, "mp4", len)
                    .await?
                    .ok_or_else(|| ImError::Protocol("missing MP4 duration".into()))?;
                (Kind::Video(ms), "video/mp4")
            }
            "amr" | "ogg" | "opus" => {
                if len > MAX_VOICE_BYTES {
                    return Err(ImError::Protocol("dingtalk voice exceeds 2 MB".into()));
                }
                let (ms, mime) = if ext == "amr" {
                    let mut bytes = Vec::with_capacity(len as usize);
                    (&mut file).take(len).read_to_end(&mut bytes).await?;
                    file.rewind().await?;
                    (amr_milliseconds(&bytes), "audio/amr")
                } else {
                    if ext == "opus" {
                        filename = format!("{}.ogg", &name[..name.len() - 5]);
                    }
                    (
                        media::milliseconds(&mut file, "ogg", len).await?,
                        "audio/ogg",
                    )
                };
                let ms = ms.ok_or_else(|| ImError::Protocol("missing voice duration".into()))?;
                (Kind::Voice(ms), mime)
            }
            // Do not claim arbitrary audio/video is playable. Let DingTalk
            // enforce its file format allowlist without altering the bytes.
            _ => (
                Kind::File {
                    name: name.clone(),
                    ext,
                },
                "application/octet-stream",
            ),
        };
        let stream = reqwest::Body::wrap_stream(ReaderStream::new(file.take(len)));
        let part = Part::stream_with_length(stream, len)
            .file_name(filename)
            .mime_str(mime)
            .map_err(|e| ImError::Protocol(e.to_string()))?;
        Ok(Self { part, kind })
    }
}

// AMR-NB and AMR-WB each store 20 ms per frame. Frame sizes include the
// one-byte header. Reject reserved modes and incomplete frames.
fn amr_milliseconds(bytes: &[u8]) -> Option<u32> {
    let (mut data, sizes): (&[u8], &[usize]) = if let Some(data) = bytes.strip_prefix(b"#!AMR\n") {
        (data, &[13, 14, 16, 18, 20, 21, 27, 32, 6])
    } else {
        let data = bytes.strip_prefix(b"#!AMR-WB\n")?;
        (data, &[18, 24, 33, 37, 41, 47, 51, 59, 61, 6])
    };
    let mut ms = 0;
    while let Some(&header) = data.first() {
        let mode = usize::from((header >> 3) & 15);
        let size = if mode == 15 { 1 } else { *sizes.get(mode)? };
        data = data.get(size..)?;
        ms += 20;
    }
    (ms > 0).then_some(ms)
}

impl DingTalkChannel {
    pub(super) async fn upload(&self, token: &str, upload: Upload) -> ImResult<Template> {
        let id = self
            .upload_media(token, upload.kind.media_type(), upload.part)
            .await?;
        let cover = if matches!(upload.kind, Kind::Video(_)) {
            let part = Part::bytes(media::video_cover()?)
                .file_name("cover.png")
                .mime_str("image/png")
                .map_err(|e| ImError::Protocol(e.to_string()))?;
            Some(self.upload_media(token, "image", part).await?)
        } else {
            None
        };
        upload.kind.template(id, cover)
    }

    async fn upload_media(&self, token: &str, kind: &'static str, part: Part) -> ImResult<String> {
        let form = Form::new().text("type", kind).part("media", part);
        let req = self
            .client
            .post("https://oapi.dingtalk.com/media/upload")
            .timeout(Duration::from_secs(120))
            .query(&[("access_token", token)])
            .multipart(form);
        let body = request("upload", req).await?;
        body["media_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| ImError::Protocol("dingtalk upload missing media_id".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::AttachmentKind;

    #[test]
    fn templates_keep_raw_media_ids_and_use_correct_duration_units() {
        let image = Kind::Image.template("@image".into(), None).unwrap();
        assert_eq!(image.key, "sampleImageMsg");
        assert_eq!(image.params, json!({"photoURL":"@image"}));
        let voice = Kind::Voice(2400).template("@voice".into(), None).unwrap();
        assert_eq!(voice.key, "sampleAudio");
        assert_eq!(voice.params, json!({"duration":"2400","mediaId":"@voice"}));
        assert!(Kind::Video(2400).template("$v".into(), None).is_err());
        let video = Kind::Video(2400)
            .template("$v".into(), Some("$cover".into()))
            .unwrap();
        assert_eq!(video.key, "sampleVideo");
        assert_eq!(video.params["videoMediaId"], "$v");
        assert_eq!(video.params["picMediaId"], "$cover");
        assert_eq!(video.params["videoType"], "mp4");
        assert_eq!(video.params["duration"], "2");
    }

    #[test]
    fn amr_duration_handles_both_bandwidths_and_truncation() {
        for (header, size) in [(b"#!AMR\n".as_slice(), 13), (b"#!AMR-WB\n".as_slice(), 18)] {
            let mut data = header.to_vec();
            assert_eq!(amr_milliseconds(&data), None);
            data.resize(data.len() + 2 * size, 0);
            assert_eq!(amr_milliseconds(&data), Some(40));
            data.pop();
            assert_eq!(amr_milliseconds(&data), None);
        }
        assert_eq!(amr_milliseconds(b"#!AMR\n\x68"), None);
    }

    #[tokio::test]
    async fn validate_before_upload_and_preserve_original_filename() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let mut a = Attachment {
            path: tmp.path().into(),
            filename: "项目.PDF".into(),
            kind: AttachmentKind::File,
            mime_type: None,
            transcript: None,
        };
        assert!(Upload::open(&a).await.is_err());
        tmp.as_file().set_len(MAX_FILE_BYTES + 1).unwrap();
        assert!(Upload::open(&a).await.is_err());
        tmp.as_file().set_len(MAX_FILE_BYTES).unwrap();
        let file = Upload::open(&a).await.unwrap();
        assert_eq!(file.kind.media_type(), "file");
        let msg = file.kind.template("@doc".into(), None).unwrap();
        assert_eq!(msg.key, "sampleFile");
        assert_eq!(msg.params["fileName"], "项目.PDF");
        assert_eq!(msg.params["fileType"], "pdf");
        a.filename = "test.ogg".into();
        assert!(matches!(Upload::open(&a).await, Err(ImError::Protocol(s)) if s.contains("2 MB")));
        tmp.as_file().set_len(24).unwrap();
        for invalid in ["bad.mp4", "bad.amr", "bad.ogg", "../file", "bad\r\nname"] {
            a.filename = invalid.into();
            assert!(Upload::open(&a).await.is_err(), "{invalid}");
        }
        a.filename = "preview.PNG".into();
        assert_eq!(Upload::open(&a).await.unwrap().kind.media_type(), "image");
    }
}
