//! Bounded, cancellable, shell-free decoders for snapshots and authorized local
//! files. Never infer a playlist demuxer from untrusted input.
use super::*;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::Command,
};

pub(super) const MAX_FRAME: usize = 5 * 1024 * 1024;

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

pub(super) fn video(path: &Path, mime: &str, start: f64, filter: &str) -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-nostats",
        "-xerror",
        "-threads",
        "4",
        "-filter_threads",
        "1",
        "-max_pixels",
        "40000000",
        "-ss",
        &format!("{start:.6}"),
    ]);
    input(&mut cmd, mime, path);
    // The filter's PTS is relative to the input seek. Use integer microseconds,
    // not showinfo's rounded pts_time or an assumed constant frame rate.
    cmd.args([
        "-v",
        "info",
        "-map",
        "0:V:0",
        "-an",
        "-vf",
        &format!("{filter},settb=AVTB,showinfo=checksum=0"),
        "-fps_mode",
        "passthrough",
        "-threads",
        "1",
    ]);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped());
    cmd
}

pub(super) async fn timestamps(
    stderr: tokio::process::ChildStderr,
    start: f64,
    mut emit: impl FnMut(f64) -> Result<()>,
) -> Result<()> {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut reader)
            .take(8192)
            .read_until(b'\n', &mut line)
            .await?
            == 0
        {
            break;
        }
        if !line.starts_with(b"[Parsed_showinfo_") {
            continue;
        }
        let line = String::from_utf8_lossy(&line);
        if let Some((_, rest)) = line.split_once(" pts:") {
            let pts = rest
                .split_whitespace()
                .next()
                .context("Missing frame timestamp")?
                .parse::<i64>()?;
            emit(start + pts as f64 / 1_000_000.)?;
        }
    }
    Ok(())
}

pub(super) async fn frame(
    path: &Path,
    mime: &str,
    time: f64,
    original: bool,
) -> Result<(f64, Vec<u8>)> {
    let filter = if original {
        "null"
    } else {
        "scale=w='min(960,iw)':h='min(720,ih)':force_original_aspect_ratio=decrease"
    };
    let limit = if original { MAX_FRAME } else { 512 * 1024 };
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut child = video(path, mime, time, filter)
            .args([
                "-frames:v",
                "1",
                "-c:v",
                "mjpeg",
                "-q:v",
                if original { "2" } else { "3" },
                "-f",
                "image2pipe",
                "pipe:1",
            ])
            .spawn()?;
        let mut first = None;
        let mut jpeg = Vec::new();
        let mut out = child.stdout.take().unwrap().take(limit as u64 + 1);
        let timing = timestamps(child.stderr.take().unwrap(), time, |t| {
            first.get_or_insert(t);
            Ok(())
        });
        tokio::try_join!(timing, async {
            out.read_to_end(&mut jpeg).await?;
            ensure!(jpeg.len() <= limit, "Frame exceeds {limit} bytes");
            Ok(())
        })?;
        ensure!(
            child.wait().await?.success() && !jpeg.is_empty(),
            "{0}",
            source::DECODE_ERROR
        );
        Ok((first.context("Missing frame timestamp")?, jpeg))
    })
    .await
    .context("Frame decoder exceeded 10 seconds")?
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
