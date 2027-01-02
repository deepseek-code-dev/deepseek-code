//! Transcribe files with the local models, without dcl or its settings.
use anyhow::{ensure, Context, Result};
use clap::{Parser, ValueEnum};
use deepseek_code_asr::{CallLanguage, Engine, StreamEvent, TinyAsr};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Copy, ValueEnum)]
enum Model {
    Tinyasr,
    Whisper,
    Qwen,
    #[value(name = "qwen-1.7b")]
    QwenLarge,
}

/// Offline speech recognition for audio files.
///
/// Prints one JSON object per file. Files other than 16-bit WAV need ffmpeg.
#[derive(Parser)]
#[command(name = "deepseek-code-asr", version)]
struct Args {
    /// Audio or video files
    #[arg(required_unless_present = "install")]
    files: Vec<PathBuf>,
    #[arg(long, value_enum, default_value = "whisper")]
    model: Model,
    /// auto, zh or en
    #[arg(long, default_value = "auto")]
    language: String,
    /// Recognize turn by turn as in a call, and print how long each took.
    /// Uses TinyASR, and Qwen3-ASR or Whisper for the final text if installed
    #[arg(long, conflicts_with = "model")]
    live: bool,
    /// The files are turns of one person in a call, in order
    #[arg(long, requires = "live")]
    one_speaker: bool,
    /// Download the model first (TinyASR ~75 MB, Whisper ~190 MB, Qwen ~850 MB, Qwen 1.7B ~1.5 GB)
    #[arg(long)]
    install: bool,
    /// Folder with the models [default: ~/.deepseek-code/resources/voice]
    #[arg(long)]
    models: Option<PathBuf>,
}

/// 16 kHz mono WAV, whatever the file holds.
fn read(path: &Path) -> Result<Vec<u8>> {
    ensure!(path.is_file(), "No such file");
    let output = Command::new("ffmpeg")
        // A recording still in progress, or cut short, states no length yet.
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args([
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
            "-f",
            "s16le",
            "-",
        ])
        .stderr(Stdio::piped())
        .output();
    let pcm = match output {
        Ok(out) if out.status.success() => out.stdout,
        Ok(out) => anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim()),
        // Without ffmpeg the recognizer itself reads plain WAV files.
        Err(_) => return Ok(std::fs::read(path)?),
    };
    let size = pcm.len() as u32;
    let mut wav = Vec::with_capacity(pcm.len() + 44);
    for part in [
        &b"RIFF"[..],
        &(size + 36).to_le_bytes(),
        b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data",
        &size.to_le_bytes(),
        &pcm,
    ] {
        wav.extend_from_slice(part);
    }
    Ok(wav)
}

fn live(
    models: &TinyAsr,
    wav: &[u8],
    language: &str,
    speaker: Arc<Mutex<CallLanguage>>,
) -> Result<serde_json::Value> {
    let pcm: Vec<f32> = hound::WavReader::new(wav)?
        .samples::<i16>()
        .map(|s| s.map(|s| f32::from(s) / 32768.))
        .collect::<Result<_, _>>()?;
    let mut session = models.resume(Some(language), speaker)?;
    let (mut turns, mut text, mut speaking) = (Vec::new(), String::new(), None);
    let mut take = |events: Vec<StreamEvent>, spent: Instant, heard: f64| {
        for event in events {
            match event {
                StreamEvent::Commit(words) => text.push_str(&words),
                StreamEvent::Partial(_) => (),
                StreamEvent::Speaking => speaking = Some(heard),
                StreamEvent::Eou { at, .. } => turns.push(json!({
                    "speaking": speaking.take(),
                    "end": at,
                    "text": std::mem::take(&mut text).trim(),
                    "final_ms": spent.elapsed().as_millis() as u64,
                })),
            }
        }
    };
    for (i, chunk) in pcm.chunks(320).enumerate() {
        let spent = Instant::now();
        take(session.push(chunk)?, spent, (i + 1) as f64 / 50.);
    }
    let spent = Instant::now();
    take(session.finish()?, spent, pcm.len() as f64 / 16_000.);
    Ok(json!({ "turns": turns }))
}

async fn run(args: Args) -> Result<bool> {
    let models = match args.models {
        Some(dir) => dir,
        None => {
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
            std::env::var_os("DEEPSEEK_CODE_DATA_DIR")
                .map(PathBuf::from)
                .or_else(|| home.map(|home| PathBuf::from(home).join(".deepseek-code")))
                .context("No home folder; pass --models")?
                .join("resources/voice")
        }
    };
    let engine = match args.model {
        Model::Tinyasr => Engine::TinyAsr,
        Model::Whisper => Engine::Whisper,
        Model::Qwen => Engine::Qwen,
        Model::QwenLarge => Engine::QwenLarge,
    };
    if args.install {
        std::fs::create_dir_all(&models)?;
        engine.install(&models).await?;
    }
    let session = args.live.then(|| TinyAsr::load(&models)).transpose()?;
    let speaker = Arc::default();
    let mut ok = true;
    for file in &args.files {
        let started = Instant::now();
        let result = match read(file) {
            Ok(wav) => match &session {
                Some(session) => {
                    let speaker = if args.one_speaker {
                        Arc::clone(&speaker)
                    } else {
                        Arc::default()
                    };
                    live(session, &wav, &args.language, speaker)
                }
                None => engine
                    .recognize(&models, wav, Some(&args.language))
                    .await
                    .map(|t| {
                        let lines: Vec<_> = t
                            .segments
                            .iter()
                            .map(|s| json!({"start": s.start, "end": s.end, "text": s.text.trim()}))
                            .collect();
                        json!({"text": t.text, "segments": lines})
                    }),
            },
            Err(error) => Err(error),
        };
        let mut line = result.unwrap_or_else(|error| {
            ok = false;
            json!({"error": format!("{error:#}")})
        });
        line["file"] = json!(file.display().to_string());
        line["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
        println!("{line}");
    }
    Ok(ok)
}

fn main() -> Result<()> {
    let args = Args::parse();
    let ok = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run(args))?;
    std::process::exit(i32::from(!ok));
}
