//! Bounded, cancellable, shell-free decoders for snapshots and authorized local
//! files. Never infer a playlist demuxer from untrusted input.
use super::*;
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

pub(super) async fn run(mut command: Command, limit: usize) -> Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(10), async move {
        let mut child = command
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut out = Vec::new();
        child
            .stdout
            .take()
            .context("Missing media output")?
            .take(limit as u64 + 1)
            .read_to_end(&mut out)
            .await?;
        ensure!(out.len() <= limit, "Decoded output exceeds {limit} bytes");
        ensure!(
            child.wait().await?.success() && !out.is_empty(),
            "Cannot decode media"
        );
        Ok(out)
    })
    .await
    .context("Media decoder exceeded 10 seconds")?
}

fn input(cmd: &mut Command, mime: &str, path: &Path) {
    let format = match mime {
        "audio/wav" => "wav",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "video/webm" => "matroska",
        "video/x-msvideo" => "avi",
        _ => "mov",
    };
    cmd.args([
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-f",
        format,
        "-i",
    ])
    .arg(path);
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Info {
    pub duration: f64,
    pub fps: f64,
    pub audio: bool,
    pub video: bool,
}

pub(super) async fn probe(path: &Path, mime: &str) -> Result<Info> {
    let mut cmd = Command::new("ffprobe");
    cmd.args([
        "-show_entries",
        "format=duration:stream=codec_type,avg_frame_rate:stream_disposition=attached_pic",
        "-of",
        "json",
    ]);
    input(&mut cmd, mime, path);
    let result: Value = serde_json::from_slice(&run(cmd, 65536).await?)?;
    let mut info = Info::default();
    info.duration = result["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or_default();
    for stream in result["streams"].as_array().context("No streams")? {
        if stream["codec_type"] == "audio" {
            info.audio = true;
        }
        if stream["codec_type"] == "video" && stream["disposition"]["attached_pic"] != 1 {
            info.video = true;
            if let Some((a, b)) = stream["avg_frame_rate"]
                .as_str()
                .and_then(|s| s.split_once('/'))
            {
                info.fps = a.parse::<f64>()? / b.parse::<f64>()?.max(1.0);
            }
        }
    }
    ensure!(
        info.duration.is_finite() && info.duration > 0.0 && (info.video || info.audio),
        "Unknown stream duration"
    );
    Ok(info)
}

fn seek(path: &Path, mime: &str, start: f64) -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-threads", "1", "-ss", &format!("{start:.6}")]);
    input(&mut cmd, mime, path);
    cmd
}

pub(super) async fn frame(path: &Path, mime: &str, time: f64) -> Result<Vec<u8>> {
    let mut cmd = seek(path, mime, time);
    cmd.args([
        "-frames:v",
        "1",
        "-an",
        "-vf",
        "scale=w='min(960,iw)':h='min(720,ih)':force_original_aspect_ratio=decrease",
        "-threads",
        "1",
        "-c:v",
        "mjpeg",
        "-q:v",
        "3",
        "-f",
        "image2pipe",
        "pipe:1",
    ]);
    run(cmd, 512 * 1024).await
}

pub(super) async fn audio(path: &Path, mime: &str, start: f64, length: f64) -> Result<Vec<u8>> {
    let mut cmd = seek(path, mime, start);
    cmd.args([
        "-t",
        &format!("{length:.6}"),
        "-vn",
        "-ac",
        "1",
        "-ar",
        "16000",
        "-c:a",
        "pcm_s16le",
        "-f",
        "wav",
        "pipe:1",
    ]);
    let mut bytes = run(cmd, 10 * 1024 * 1024).await?;
    // A pipe is not seekable: ffmpeg writes sentinel RIFF and data lengths.
    let size = bytes.len() as u32;
    let offset = bytes
        .windows(4)
        .position(|w| w == b"data")
        .context("Invalid WAV output")?
        + 4;
    ensure!(bytes.len() > offset + 4, "No audio in this range");
    bytes[4..8].copy_from_slice(&(size - 8).to_le_bytes());
    bytes[offset..offset + 4].copy_from_slice(&(size - offset as u32 - 4).to_le_bytes());
    Ok(bytes)
}

pub(super) async fn page(path: &Path, page: usize) -> Result<Vec<u8>> {
    let number = page.to_string();
    const LIMIT: usize = 2 * 1024 * 1024;
    if let Some(service) = crate::ocr::service() {
        let config = service.config();
        let mut cmd = Command::new(&config.worker);
        cmd.arg("--render-page").arg(path).arg(&number);
        if let Some(dll) = &config.pdfium_dll {
            cmd.arg(dll);
        }
        if let Ok(bytes) = run(cmd, LIMIT).await {
            if bytes.starts_with(b"\x89PNG") {
                return Ok(bytes);
            }
        }
    }
    // Unix installations without a pinned PDFium runtime may already have
    // Poppler. Request exactly one page and bound both dimensions and stdout.
    #[cfg(unix)]
    {
        let mut cmd = Command::new("pdftoppm");
        cmd.args([
            "-f",
            &number,
            "-l",
            &number,
            "-singlefile",
            "-scale-to",
            "1450",
            "-png",
        ])
        .arg(path);
        return run(cmd, LIMIT).await;
    }
    #[cfg(not(unix))]
    anyhow::bail!("PDF page renderer unavailable")
}
