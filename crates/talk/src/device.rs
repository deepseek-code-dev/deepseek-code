//! The microphone and the speakers. A thread owns the streams, which cannot be
//! sent between threads.
use crate::echo::Rate;
use anyhow::{anyhow, Result};
use deepseek_code_speech_services::VOICE_HZ;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
        Arc, Mutex,
    },
};

/// Mono sound, with its sample rate.
pub enum Block {
    Captured(u32, Vec<f32>),
    Played(u32, Vec<f32>),
}

struct Queue {
    hz: u32,
    rate: Option<Rate>,
    samples: VecDeque<f32>,
}

/// What is still to be played.
pub struct Speaker(Mutex<Queue>);

impl Default for Speaker {
    fn default() -> Self {
        Self(Mutex::new(Queue {
            hz: 48_000,
            rate: None,
            samples: VecDeque::new(),
        }))
    }
}

impl Speaker {
    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds speech at [`VOICE_HZ`].
    pub fn push(&self, pcm: &[i16]) -> Result<()> {
        let samples: Vec<_> = pcm.iter().map(|s| f32::from(*s) / 32768.).collect();
        let mut queue = self.queue();
        let hz = queue.hz;
        let rate = match &mut queue.rate {
            Some(rate) => rate,
            none => none.insert(Rate::new(VOICE_HZ, hz)?),
        };
        rate.follow(VOICE_HZ, hz)?;
        let samples = rate.push(&samples)?;
        queue.samples.extend(samples);
        Ok(())
    }

    pub fn clear(&self) {
        let mut queue = self.queue();
        queue.samples.clear();
        queue.rate = None;
    }

    pub fn queued_ms(&self) -> usize {
        let queue = self.queue();
        queue.samples.len() * 1000 / queue.hz as usize
    }

    /// The next samples for a device, silence after the last one.
    pub fn take(&self, hz: u32, count: usize) -> Vec<f32> {
        let mut queue = self.queue();
        if queue.hz != hz {
            // Only at the beginning, or when another device took over.
            queue.hz = hz;
            queue.samples.clear();
        }
        let ready = count.min(queue.samples.len());
        let mut samples: Vec<_> = queue.samples.drain(..ready).collect();
        samples.resize(count, 0.);
        samples
    }
}

pub struct Devices {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Devices {
    /// Blocks until sound flows. `failed` is called if it ends later.
    pub fn open(
        speaker: Arc<Speaker>,
        blocks: SyncSender<Block>,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let (ready, opened) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                if let Err(e) = native::run(&speaker, &blocks, &stopped, &ready) {
                    // Before the first sound the caller gets the error.
                    if let Err(
                        std::sync::mpsc::TrySendError::Full(e)
                        | std::sync::mpsc::TrySendError::Disconnected(e),
                    ) = ready.try_send(Err(e))
                    {
                        failed(format!("Voice stopped: {:#}", e.unwrap_err()));
                    }
                }
            })?;
        let devices = Self {
            stop,
            thread: Some(thread),
        };
        opened
            .recv()
            .map_err(|_| anyhow!("the audio thread ended"))??;
        Ok(devices)
    }
}

#[cfg(target_os = "android")]
mod native {
    use super::*;
    pub fn run(
        _: &Arc<Speaker>,
        _: &SyncSender<Block>,
        _: &AtomicBool,
        _: &SyncSender<Result<()>>,
    ) -> Result<()> {
        anyhow::bail!("this system has no microphone for terminal programs")
    }
}

#[cfg(not(target_os = "android"))]
mod native {
    use super::*;
    use anyhow::{bail, Context};
    use cpal::{
        traits::{DeviceTrait, HostTrait, StreamTrait},
        Device, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig, StreamError,
        SupportedStreamConfig,
    };
    use std::time::Duration;

    /// A headset that is plugged in or taken off ends the streams.
    const REOPEN: usize = 5;

    type Failure = Arc<Mutex<Option<String>>>;

    pub fn run(
        speaker: &Arc<Speaker>,
        blocks: &SyncSender<Block>,
        stop: &AtomicBool,
        ready: &SyncSender<Result<()>>,
    ) -> Result<()> {
        let mut streams = open(speaker, blocks)?;
        let _ = ready.try_send(Ok(()));
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
            let failure = streams.2.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some(mut failure) = failure else {
                continue;
            };
            drop(streams);
            let mut tries = 0;
            streams = loop {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if tries == REOPEN {
                    bail!("the sound device failed: {failure}");
                }
                tries += 1;
                std::thread::sleep(Duration::from_millis(500));
                match open(speaker, blocks) {
                    Ok(streams) => break streams,
                    Err(e) => failure = format!("{e:#}"),
                }
            };
        }
        Ok(())
    }

    fn open(
        speaker: &Arc<Speaker>,
        blocks: &SyncSender<Block>,
    ) -> Result<(Stream, Stream, Failure)> {
        let host = cpal::default_host();
        let failure = Failure::default();
        // A Bluetooth headset changes its rate once the microphone is in use.
        let microphone = host
            .default_input_device()
            .context("no microphone was found")?;
        #[cfg(test)]
        let microphone = named("DCL_TEST_MICROPHONE", host.input_devices()?).unwrap_or(microphone);
        let config = microphone
            .default_input_config()
            .context("the microphone cannot be used; check the system's privacy settings")?;
        let input = match config.sample_format() {
            SampleFormat::F32 => input::<f32>(&microphone, &config, blocks, &failure),
            SampleFormat::I16 => input::<i16>(&microphone, &config, blocks, &failure),
            SampleFormat::U16 => input::<u16>(&microphone, &config, blocks, &failure),
            SampleFormat::I32 => input::<i32>(&microphone, &config, blocks, &failure),
            other => bail!("the microphone uses the unsupported format {other}"),
        }
        .context("the microphone did not start")?;
        input.play().context("the microphone did not start")?;
        let speakers = host
            .default_output_device()
            .context("no speakers were found")?;
        #[cfg(test)]
        let speakers = named("DCL_TEST_SPEAKERS", host.output_devices()?).unwrap_or(speakers);
        let config = speakers
            .default_output_config()
            .context("the speakers cannot be used")?;
        let output = match config.sample_format() {
            SampleFormat::F32 => output::<f32>(&speakers, &config, speaker, blocks, &failure),
            SampleFormat::I16 => output::<i16>(&speakers, &config, speaker, blocks, &failure),
            SampleFormat::U16 => output::<u16>(&speakers, &config, speaker, blocks, &failure),
            SampleFormat::I32 => output::<i32>(&speakers, &config, speaker, blocks, &failure),
            other => bail!("the speakers use the unsupported format {other}"),
        }
        .context("the speakers did not start")?;
        output.play().context("the speakers did not start")?;
        Ok((input, output, failure))
    }

    /// A loopback device lets a test run without a sound in the room.
    #[cfg(test)]
    fn named(variable: &str, mut devices: impl Iterator<Item = Device>) -> Option<Device> {
        let name = std::env::var(variable).ok()?;
        devices.find(|d| d.name().is_ok_and(|n| n.contains(&name)))
    }

    fn note(failure: &Failure) -> impl FnMut(StreamError) + Send + 'static {
        let failure = failure.clone();
        move |e| *failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string())
    }

    fn input<T: SizedSample>(
        device: &Device,
        config: &SupportedStreamConfig,
        blocks: &SyncSender<Block>,
        failure: &Failure,
    ) -> Result<Stream>
    where
        f32: FromSample<T>,
    {
        let config: StreamConfig = config.config();
        let (hz, channels) = (config.sample_rate.0, usize::from(config.channels));
        let blocks = blocks.clone();
        let heard = move |data: &[T], _: &cpal::InputCallbackInfo| {
            let mono = data.chunks_exact(channels).map(|frame| {
                let sum: f32 = frame.iter().map(|s| f32::from_sample(*s)).sum();
                sum / channels as f32
            });
            // Never wait here. A gap is better than a stuck device.
            let _ = blocks.try_send(Block::Captured(hz, mono.collect()));
        };
        Ok(device.build_input_stream(&config, heard, note(failure), None)?)
    }

    fn output<T: SizedSample + FromSample<f32>>(
        device: &Device,
        config: &SupportedStreamConfig,
        speaker: &Arc<Speaker>,
        blocks: &SyncSender<Block>,
        failure: &Failure,
    ) -> Result<Stream> {
        let config: StreamConfig = config.config();
        let (hz, channels) = (config.sample_rate.0, usize::from(config.channels));
        let (speaker, blocks) = (speaker.clone(), blocks.clone());
        let fill = move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let samples = speaker.take(hz, data.len() / channels);
            for (frame, sample) in data.chunks_mut(channels).zip(&samples) {
                frame.fill(T::from_sample(*sample));
            }
            let _ = blocks.try_send(Block::Played(hz, samples));
        };
        Ok(device.build_output_stream(&config, fill, note(failure), None)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_follows_the_rate_of_the_device() {
        let speaker = Speaker::default();
        assert_eq!(speaker.take(44_100, 4), [0.; 4]);
        speaker.push(&[8000; 24_000]).unwrap();
        assert!(
            (960..=1000).contains(&speaker.queued_ms()),
            "{}",
            speaker.queued_ms()
        );
        let sound = speaker.take(44_100, 4410);
        assert!(
            (sound[4000] - 8000. / 32768.).abs() < 0.01,
            "{}",
            sound[4000]
        );
        speaker.clear();
        assert_eq!(speaker.queued_ms(), 0);
        assert_eq!(speaker.take(44_100, 2), [0.; 2]);
    }
}
