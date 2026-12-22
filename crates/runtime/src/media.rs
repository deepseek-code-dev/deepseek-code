//! Durable input snapshots. History carries a capability, never a caller-supplied
//! filesystem path to dereference on replay. Binary data is content addressed.
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod delivery;
mod pdf;
pub(crate) use pdf::defer_missing_ocr;
mod sample;
mod scan;
mod source;
mod transcript;
mod turn;
pub use source::from_path;
pub(crate) use source::{read_path, read_path_sync};
pub(crate) use turn::{scope, validate_segment, warn};
#[cfg(test)]
mod tests;
mod wire;
pub(crate) use wire::expand;

pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_PDF_BYTES: usize = 128 * 1024 * 1024;
const PREFIX: &str = "[[dc-media:";

pub fn detect(bytes: &[u8]) -> Option<&'static str> {
    Some(if bytes.starts_with(b"%PDF-") {
        "application/pdf"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        "audio/wav"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"AVI ") {
        "video/x-msvideo"
    } else if bytes.starts_with(b"ID3")
        || (bytes.first() == Some(&255) && bytes.get(1).is_some_and(|b| b & 0xe6 == 0xe2))
    {
        "audio/mpeg"
    } else if bytes.starts_with(b"fLaC") {
        "audio/flac"
    } else if bytes.starts_with(b"OggS") {
        "audio/ogg"
    } else if bytes.starts_with(b"\x1a\x45\xdf\xa3") {
        "video/webm"
    } else if bytes.get(4..8) == Some(b"ftyp") {
        match bytes.get(8..12) {
            Some(b"M4A " | b"M4B ") => "audio/mp4",
            Some(b"qt  ") => "video/quicktime",
            _ => "video/mp4",
        }
    } else {
        return None;
    })
}

pub fn sniff_file(path: &Path) -> Option<&'static str> {
    let mut header = [0; 32];
    let mut file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let n = file.read(&mut header).ok()?;
    detect(&header[..n]).or_else(|| crate::runtime::image_media_type_from_bytes(&header[..n]))
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    digest: String,
    name: String,
    mime: String,
    size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modified: Option<std::time::SystemTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    samples: Option<source::Samples>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failure: Option<String>,
    pages: Option<String>,
    start_seconds: Option<f64>,
    end_seconds: Option<f64>,
    fps: Option<f64>,
    #[serde(default)]
    output: Output,
    #[serde(default)]
    original: bool,
    #[serde(default)]
    scan: bool,
    // A Read result already contains OCR/text for exactly this range.
    read: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    missing_text: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ocr_complete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    missing_ocr_pages: Vec<u32>,
}

#[derive(Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Output {
    #[default]
    Both,
    Frames,
    Audio,
}

fn root() -> Result<PathBuf> {
    Ok(crate::runtime::resolve_default_data_dir()?.join("data/media"))
}

fn save(dir: &Path, key: &str, bytes: &[u8]) -> Result<()> {
    let path = dir.join(key);
    if !path.exists() {
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(bytes)?;
        if let Err(err) = temp.persist_noclobber(&path) {
            if err.error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(err.into());
            }
        }
    }
    Ok(())
}

impl Snapshot {
    fn new(name: &str, mime: &str, size: u64, args: Option<&Value>) -> Self {
        let input = args.unwrap_or(&Value::Null);
        Self {
            digest: String::new(),
            name: name.into(),
            mime: mime.into(),
            size,
            modified: None,
            samples: None,
            failure: None,
            pages: input["pages"].as_str().map(String::from),
            start_seconds: input["start_seconds"].as_f64(),
            end_seconds: input["end_seconds"].as_f64(),
            fps: input["fps"].as_f64(),
            output: serde_json::from_value(input["output"].clone()).unwrap_or_default(),
            original: input["resolution"] == "original",
            scan: input["scan"] == true,
            read: args.is_some(),
            missing_text: input["missing_text"] == true,
            ocr_complete: input["ocr_complete"] == true,
            missing_ocr_pages: Vec::new(),
        }
    }

    fn save(&self, dir: &Path) -> Result<Value> {
        let metadata = serde_json::to_vec(self)?;
        let id = Uuid::from_slice(&Sha256::digest(&metadata)[..16])?;
        save(dir, &format!("{id}.json"), &metadata)?;
        Ok(
            json!({"type":"attachment","fileName":self.name,"size":self.size,
            "source":{"type":"media_ref","media_type":self.mime,"id":id}}),
        )
    }
}

fn blob(dir: &Path, bytes: &[u8]) -> Result<String> {
    let digest = format!("{:x}", Sha256::digest(bytes));
    save(dir, &digest, bytes)?;
    Ok(digest)
}

async fn load_blob(dir: &Path, digest: &str, limit: usize) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid media digest"
    );
    let mut bytes = Vec::new();
    tokio::fs::File::open(dir.join(digest))
        .await?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(
        bytes.len() <= limit && format!("{:x}", Sha256::digest(&bytes)) == digest,
        "Stored media was modified"
    );
    Ok(bytes)
}

fn snapshot(dir: &Path, name: &str, bytes: &[u8], args: Option<&Value>) -> Result<Snapshot> {
    if bytes.starts_with(b"%PDF-") {
        ensure!(bytes.len() <= MAX_PDF_BYTES, "PDF exceeds 128 MiB");
    } else {
        ensure!(
            bytes.len() <= MAX_BYTES,
            "Inline media exceeds 16 MiB; select a local path instead"
        );
    }
    let mime = detect(bytes).context("Unrecognized media signature")?;
    let mut snapshot = Snapshot::new(name, mime, bytes.len() as u64, args);
    fs::create_dir_all(dir)?;
    snapshot.digest = blob(dir, bytes)?;
    Ok(snapshot)
}

fn store(dir: &Path, name: &str, bytes: &[u8], args: Option<&Value>) -> Result<Value> {
    snapshot(dir, name, bytes, args)?.save(dir)
}

/// Record OCR gaps without retaining a second copy while Read consumes the PDF.
pub(crate) fn pdf_marker(
    path: &Path,
    bytes: &[u8],
    pages: Option<&str>,
) -> impl FnOnce(&Value) -> String + use<> {
    let name = path.to_string_lossy().into_owned();
    let prepared = root().and_then(|dir| {
        let snap = snapshot(&dir, &name, bytes, Some(&json!({"pages":pages})))?;
        Ok((dir, snap))
    });
    move |result| {
        prepared
            .and_then(|(dir, mut snap)| {
                snap.missing_text = pdf::missing_text(result);
                if result["ocr_unavailable"] == crate::ocr::pdf::MISSING_PACKAGE {
                    snap.missing_ocr_pages =
                        serde_json::from_value(result["failed_ocr_pages"].clone())?;
                }
                snap.ocr_complete = result["ocr_pages"].as_u64().unwrap_or(0) > 0
                    && !snap.missing_text
                    && snap.missing_ocr_pages.is_empty();
                marker(&snap.save(&dir)?)
            })
            .unwrap_or_else(|err| format!("[{name}: {err}]"))
    }
}

pub(crate) fn marker(block: &Value) -> Result<String> {
    let id = Uuid::parse_str(
        block["source"]["id"]
            .as_str()
            .context("Missing media reference")?,
    )?;
    Ok(format!("{PREFIX}{id}]]"))
}

pub(crate) fn read_marker(path: &Path, bytes: &[u8], args: &Value) -> String {
    let name = path.to_string_lossy();
    match root()
        .and_then(|dir| store(&dir, &name, bytes, Some(args)))
        .and_then(|b| marker(&b))
    {
        Ok(text) => text,
        Err(err) => format!("[{name}, {} bytes: {err}]", bytes.len()),
    }
}

pub(crate) fn normalize(block: &Value) -> Result<Option<Value>> {
    let source = &block["source"];
    if block["type"] == "attachment" && source["type"] == "media_ref" {
        marker(block)?;
        return Ok(Some(block.clone()));
    }
    let payload = block["audio_url"]
        .as_str()
        .or_else(|| block["video_url"].as_str())
        .or_else(|| block.pointer("/video_url/url").and_then(Value::as_str))
        .or_else(|| block["file_data"].as_str())
        .or_else(|| block.pointer("/file/file_data").and_then(Value::as_str));
    let encoded = if let Some(value) = payload {
        if value.starts_with("data:") {
            value.split_once(";base64,").map(|(_, data)| data)
        } else {
            // Some SDKs supply raw file_data rather than a data URL. Never
            // dereference remote URLs or file paths from content blocks.
            Some(value)
        }
    } else {
        source["data"]
            .as_str()
            .or_else(|| block.pointer("/input_audio/data").and_then(Value::as_str))
            .or_else(|| block["data"].as_str())
    };
    let Some(encoded) = encoded else {
        return Ok(None);
    };
    let bytes = STANDARD.decode(encoded).context("Invalid media base64")?;
    let Some(mime) = detect(&bytes) else {
        return Ok(None);
    };
    let name = block["fileName"]
        .as_str()
        .or_else(|| block["filename"].as_str())
        .or_else(|| block.pointer("/file/filename").and_then(Value::as_str))
        .unwrap_or(match mime {
            "application/pdf" => "document.pdf",
            _ => "attachment",
        });
    ensure!(
        !name.is_empty() && name.len() <= 1024 && !name.chars().any(char::is_control),
        "Invalid attachment fileName"
    );
    if let Some(size) = block.get("size") {
        ensure!(
            size.as_u64() == Some(bytes.len() as u64),
            "Attachment size does not match its bytes"
        );
    }
    Ok(Some(store(&root()?, name, &bytes, None)?))
}
