//! Native device adapter. A dedicated thread owns CPAL's non-Send stream.
use deepseek_code_core::db::session_store::GlobalSetting;
use anyhow::{bail, ensure, Context, Result};
#[cfg(all(feature = "devices", not(target_os = "android")))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use tokio::sync::oneshot;

pub struct Recording {
    stop: Arc<AtomicBool>,
    result: oneshot::Receiver<Result<Vec<u8>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
#[cfg(not(all(feature = "devices", not(target_os = "android"))))]
impl Recording {
    pub async fn start() -> Result<Self> {
        bail!("Recording is not available in this build; transcribe an audio file instead")
    }
    pub async fn finish(self) -> Result<Vec<u8>> {
        bail!("Recording is not available in this build")
    }
}
#[cfg(all(feature = "devices", not(target_os = "android")))]
impl Recording {
    pub async fn start() -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = oneshot::channel();
        let (result_tx, result) = oneshot::channel();
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut ready = Some(ready_tx);
            let output = (|| -> Result<Vec<u8>> {
                let device = cpal::default_host()
                    .default_input_device()
                    .context("No microphone is available")?;
                let config = device
                    .default_input_config()
                    .context("Microphone permission or configuration is unavailable")?;
                let rate = config.sample_rate().0;
                let channels = config.channels();
                let buffer = Arc::new(Mutex::new(Vec::<i16>::new()));
                let error = Arc::new(Mutex::new(None::<String>));
                let failure = error.clone();
                let on_error = move |e: cpal::StreamError| {
                    *failure.lock().unwrap() = Some(e.to_string());
                };
                let max = deepseek_code_core::services::voice::MAX_AUDIO_BYTES / 2 - 22;
                macro_rules! stream {
                    ($t:ty,$convert:expr) => {{
                        let samples = buffer.clone();
                        let stop = stopped.clone();
                        device.build_input_stream(
                            &config.clone().into(),
                            move |data: &[$t], _| {
                                let mut samples = samples.lock().unwrap();
                                for &sample in data.iter().take(max.saturating_sub(samples.len())) {
                                    samples.push(($convert)(sample));
                                }
                                if samples.len() >= max {
                                    stop.store(true, Ordering::SeqCst);
                                }
                            },
                            on_error,
                            None,
                        )?
                    }};
                }
                let stream = match config.sample_format() {
                    cpal::SampleFormat::F32 => {
                        stream!(f32, |v: f32| (v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
                    }
                    cpal::SampleFormat::I16 => stream!(i16, |v: i16| v),
                    cpal::SampleFormat::U16 => stream!(u16, |v: u16| (v as i32 - 32768) as i16),
                    other => bail!("Unsupported microphone sample format: {other:?}"),
                };
                stream.play()?;
                let _ = ready.take().unwrap().send(Ok(()));
                while !stopped.load(Ordering::SeqCst) {
                    if error.lock().unwrap().is_some() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                drop(stream);
                if let Some(error) = error.lock().unwrap().take() {
                    bail!("Microphone failed: {error}");
                }
                let samples = buffer.lock().unwrap();
                ensure!(!samples.is_empty(), "Microphone returned no audio");
                Ok(wav(&samples, rate, channels))
            })();
            if let Some(ready) = ready {
                let _ = ready.send(Err(anyhow::anyhow!(
                    "{}",
                    output
                        .as_ref()
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_default()
                )));
            }
            let _ = result_tx.send(output);
        });
        let recording = Self {
            stop,
            result,
            thread: Some(thread),
        };
        ready_rx.await.context("Microphone thread exited")??;
        Ok(recording)
    }
    pub async fn finish(mut self) -> Result<Vec<u8>> {
        self.stop.store(true, Ordering::SeqCst);
        (&mut self.result)
            .await
            .context("Microphone thread exited")?
    }
}
impl Recording {
    async fn wait_for_confirmation(
        self,
        input: &mut crate::terminal::input::TerminalInput,
    ) -> Result<Option<Vec<u8>>> {
        // Drop stops the stream even when cancelled before its first sample.
        if input.recv().await.is_none() {
            return Ok(None);
        }
        self.finish().await.map(Some)
    }
}
impl Drop for Recording {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn wav(samples: &[i16], rate: u32, channels: u16) -> Vec<u8> {
    let size = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(size as usize + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(size + 36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&size.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

pub async fn configure(
    context: &deepseek_code_core::services::ServiceContext,
    endpoint: &str,
    model: Option<&str>,
    credential: &str,
    language: Option<String>,
) -> Result<()> {
    use deepseek_code_core::services::voice::{VoiceConfig, TINYASR};
    let config = if endpoint == "local" {
        let previous = context
            .global_setting::<VoiceConfig>(GlobalSetting::MachinePreference("voice"))?
            .filter(VoiceConfig::is_local);
        let model = model
            .or_else(|| previous.as_ref().map(|c| c.model.as_str()))
            .unwrap_or(TINYASR);
        let config = VoiceConfig::local(model, language)?;
        let size = deepseek_code_core::services::voice::download_mb(&config.model);
        eprintln!("Checking {} (downloads ~{size} MB if missing)…", config.model);
        tokio::select! {
            biased;
            _ = crate::signals::interrupted() => return Ok(()),
            result = config.install(&context.paths) => result?,
        }
        config
    } else {
        let config = VoiceConfig {
            endpoint: endpoint.into(),
            model: model.unwrap_or("whisper-1").into(),
            credential: credential.into(),
            language,
        };
        config.validate()?;
        config
    };
    context.save_global_setting(GlobalSetting::MachinePreference("voice"), &config)?;
    crate::services::print(&config)
}

pub async fn run(
    cli: &crate::args::Cli,
    paths: &deepseek_code_core::runtime::RuntimePaths,
    context: &deepseek_code_core::services::ServiceContext,
    file: &Option<std::path::PathBuf>,
    push_to_talk: bool,
    continuous: bool,
    send: bool,
    coordination: Option<crate::local_coordination::PreparedCoordination>,
) -> Result<()> {
    use std::io::IsTerminal;
    ensure!(
        !continuous || file.is_none(),
        "Continuous mode records the microphone; do not pass --file"
    );
    ensure!(
        file.is_some() || std::io::stdin().is_terminal(),
        "Microphone mode requires interactive stdin; use --file for scripts"
    );
    let config: deepseek_code_core::services::voice::VoiceConfig = context
        .global_setting(GlobalSetting::MachinePreference("voice"))?
        .context("Voice backend is not configured; use voice-config")?;
    config.prepare(context.credentials.as_ref())?;
    let resumed = if send {
        let resume_id = if cli.continue_session {
            Some(
                deepseek_code_core::runtime::SessionStore::new(paths.open_database()?)
                    .latest(&std::env::current_dir()?)?
                    .context("No resumable Code session in this directory")?
                    .id,
            )
        } else {
            cli.resume.clone()
        };
        if let Some(id) = &resume_id {
            let db = paths.open_database()?;
            let resumed = deepseek_code_core::runtime::SessionStore::new(db.clone()).resume(id)?;
            let workspace = db.open_session(id)?.workspace()?;
            if cli.path.is_some() {
                ensure!(
                    std::fs::canonicalize(&workspace)?
                        == std::fs::canonicalize(std::env::current_dir()?)?,
                    "--path differs from the resumed session's project"
                );
            }
            std::env::set_current_dir(workspace)?;
            Some(resumed)
        } else {
            None
        }
    } else {
        None
    };
    let mut session = if send {
        Some(
            crate::session::Session::open(
                cli,
                paths,
                crate::config::select(
                    cli,
                    paths,
                    resumed.as_ref().and_then(|s| s.model.as_deref()),
                    resumed.as_ref().and_then(|s| s.provider.as_deref()),
                )?,
                resumed.as_ref().map(|s| s.id.as_str()),
            )
            .await?,
        )
    } else {
        None
    };
    // Configuration validated and the sending session exists: publish now.
    if let (Some(prepared), Some(session)) = (coordination, session.as_mut()) {
        session.activate_coordination(prepared).await;
    }
    let mut input = if file.is_none() {
        Some(crate::session::terminal_input())
    } else {
        None
    };
    let operation = async {
        loop {
            let action = if file.is_none() {
                crate::worker_frontend::Shutdown::explicit_action()
            } else {
                Default::default()
            };
            let (bytes, mime) = if let Some(file) = file {
                let size = std::fs::metadata(file)?.len();
                ensure!(
                    size <= deepseek_code_core::services::voice::MAX_AUDIO_BYTES as u64,
                    "Audio exceeds 25 MiB"
                );
                let mime = match file.extension().and_then(|s| s.to_str()) {
                    Some("wav") => "audio/wav",
                    Some("webm") => "audio/webm",
                    Some("ogg") => "audio/ogg",
                    Some("mp3") => "audio/mpeg",
                    Some("mp4" | "m4a") => "audio/mp4",
                    _ => bail!("Unsupported audio file extension"),
                };
                (std::fs::read(file)?, mime)
            } else {
                if push_to_talk || continuous {
                    eprintln!("Press Enter to record, /exit to quit.");
                    if input
                        .as_mut()
                        .unwrap()
                        .recv()
                        .await
                        .as_deref()
                        .is_none_or(|s| s.trim() == "/exit")
                    {
                        break;
                    }
                }
                let recording = Recording::start().await?;
                eprintln!("Recording; press Enter to transcribe, Ctrl+C to cancel.");
                let Some(bytes) = recording
                    .wait_for_confirmation(input.as_mut().unwrap())
                    .await?
                else {
                    break;
                };
                (bytes, "audio/wav")
            };
            crate::worker_frontend::Shutdown::dispatch(action)?;
            eprintln!("Transcribing…");
            let text =
                deepseek_code_core::services::voice::transcribe_with(context, &config, bytes, mime)
                    .await?;
            if let Some(session) = &session {
                session
                    .turn(
                        cli,
                        &text,
                        &mut input,
                        crate::session::TurnOrigin::User(&text),
                    )
                    .await?;
            } else {
                crate::services::print(&serde_json::json!({"text":text}))?;
            }
            if !continuous {
                break;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    let result = tokio::select! {result=operation=>result,_=crate::signals::interrupted()=>Ok(())};
    if let Some(mut session) = session {
        // The operation result is captured above; shutdown still reports first.
        session.close_owned().await?;
    }
    Ok(result?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wav_preserves_pcm_sample_rate_channels_and_data() {
        let data = wav(&[-32768, 0, 32767], 16000, 1);
        assert_eq!(&data[..4], b"RIFF");
        assert_eq!(&data[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(data[24..28].try_into().unwrap()), 16000);
        assert_eq!(u32::from_le_bytes(data[40..44].try_into().unwrap()), 6);
        assert_eq!(&data[44..], &[0, 128, 0, 0, 255, 127]);
    }
    #[cfg(all(feature = "devices", not(target_os = "android")))]
    #[tokio::test]
    async fn cancelling_before_first_sample_stops_recording_without_an_audio_error() {
        for confirm in [false, true] {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            if confirm {
                tx.send(String::new()).unwrap();
            }
            drop(tx);
            let stop = Arc::new(AtomicBool::new(false));
            let (send, result) = oneshot::channel();
            send.send(Err(anyhow::anyhow!("Microphone returned no audio")))
                .unwrap();
            let recording = Recording {
                stop: stop.clone(),
                result,
                thread: None,
            };
            let audio = recording.wait_for_confirmation(&mut rx.into()).await;
            assert!(stop.load(Ordering::SeqCst));
            if confirm {
                assert_eq!(
                    audio.unwrap_err().to_string(),
                    "Microphone returned no audio"
                );
            } else {
                assert!(audio.unwrap().is_none());
            }
        }
    }

    #[tokio::test]
    #[ignore = "requires a real default microphone; captures 250 ms locally without uploading"]
    async fn native_microphone_capture_releases_the_device() {
        let recording = Recording::start()
            .await
            .expect("default microphone is unavailable");
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let audio = recording.finish().await.unwrap();
        assert!(audio.len() > 44);
        assert_eq!(&audio[..4], b"RIFF");
        let second = Recording::start().await.expect("device was not released");
        drop(second);
    }
}
