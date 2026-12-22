use super::*;
use crate::native_engine::provider_manager::ModelConfig;
use source::{Samples, DECODE_ERROR};

pub(super) enum Part {
    Text(String),
    Notice(String),
    Data {
        mime: String,
        name: String,
        bytes: Vec<u8>,
    },
}

impl Part {
    pub(super) fn data(mime: &str, name: &str, bytes: Vec<u8>) -> Self {
        Self::Data {
            mime: mime.into(),
            name: name.into(),
            bytes,
        }
    }

    pub(super) fn cost(&self) -> usize {
        match self {
            Self::Data { bytes, .. } => 4 * bytes.len().div_ceil(3) + 256,
            Self::Text(s) | Self::Notice(s) => s.len() + 64,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Route {
    Codex,
    Responses,
    Chat,
    Anthropic,
    Gemini,
    Other,
}

#[derive(Debug, PartialEq)]
pub(super) enum Delivery {
    Original,
    Pages,
    Text,
    Audio,
    Sample { frames: bool, audio: bool },
    Note,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Inputs {
    pub image: Option<bool>,
    pub pdf: Option<bool>,
    pub audio: Option<bool>,
    pub pdf_text_only: bool,
}

impl Inputs {
    fn for_model(model: &ModelConfig) -> Self {
        let types = model.inputs();
        let accepts = |kind: &str| types.as_ref().map(|list| list.iter().any(|v| v == kind));
        Self {
            image: Some(!crate::ocr::policy::image_mode(model).is_ocr()),
            pdf: accepts("pdf"),
            audio: accepts("audio"),
            pdf_text_only: model.pdf_text_only,
        }
    }
}

/// Re-evaluate on every send, including after a model or protocol switch.
pub(super) fn decide(input: Inputs, route: Route, mime: &str, segment: bool) -> Delivery {
    let audio = input.audio == Some(true) && !matches!(route, Route::Anthropic | Route::Other);
    let frames = input.image != Some(false) && route != Route::Other;
    if mime == "application/pdf" {
        if input.pdf_text_only || route == Route::Other {
            Delivery::Text
        } else if route != Route::Codex && input.pdf == Some(true) {
            Delivery::Original
        } else if frames {
            Delivery::Pages
        } else {
            Delivery::Text
        }
    } else if mime.starts_with("audio/") {
        if !audio {
            Delivery::Note
        } else if !segment && matches!(mime, "audio/wav" | "audio/mpeg") {
            Delivery::Original
        } else {
            Delivery::Audio
        }
    } else if frames || audio {
        Delivery::Sample { frames, audio }
    } else {
        Delivery::Note
    }
}

impl Snapshot {
    pub(super) fn description(&self) -> String {
        format!("{} ({}, {} bytes)", self.name, self.mime, self.size)
    }

    pub(super) fn segment(&self, duration: f64) -> Result<(f64, f64, usize)> {
        let start = self.start_seconds.unwrap_or(0.0);
        let mut end = self.end_seconds.unwrap_or(duration).min(duration);
        if self.explicit() && !self.scan {
            end = end.min(start + 60.0);
        }
        ensure!(
            start >= 0. && start < end,
            "Use a start before the end and within the media duration"
        );
        let count = if let Some(fps) = self.fps {
            ensure!(
                fps > 0. && fps <= 5.,
                "Use fps greater than 0 and at most 5"
            );
            ((((end - start) * fps - 1e-9).ceil()) as usize).clamp(1, 12)
        } else {
            8
        };
        Ok((start, end, count))
    }

    async fn sampled_parts(
        &self,
        dir: &Path,
        samples: &Samples,
        mode: Delivery,
        budget: usize,
    ) -> Result<Vec<Part>> {
        let info = &samples.info;
        let (start, end, count) = self.segment(info.duration)?;
        let mut parts = vec![];
        let mut sound = vec![];
        if info.audio && self.output != Output::Frames && !self.scan {
            let until = end.min(start + if info.video { 60. } else { 300. });
            if let Some(digest) = &samples.audio {
                if matches!(mode, Delivery::Audio | Delivery::Sample { audio: true, .. }) {
                    let wav = load_blob(dir, digest, 10 * 1024 * 1024).await?;
                    sound.push(Part::Text(format!("Audio {start:.2}–{until:.2}s:")));
                    sound.push(Part::data("audio/wav", "segment.wav", wav));
                } else {
                    sound.push(transcript::fallback(dir, digest, start, until).await);
                }
            } else {
                sound.push(Part::Notice(DECODE_ERROR.into()));
            }
        } else if !info.audio && self.output == Output::Audio {
            sound.push(Part::Notice("No audio stream in this video.".into()));
        }
        let mut next = end;
        if info.video && self.output != Output::Audio {
            parts.push(Part::Text(format!(
                "Source {:.2} fps, has audio: {}. Sample range {start:.2}–{end:.2}s.",
                info.fps, info.audio
            )));
            if let Some(report) = &samples.scan {
                parts.push(Part::Text(report.summary()));
            }
            if matches!(mode, Delivery::Sample { frames: true, .. }) {
                // Keep the label and its image indivisible. Reserve room for
                // sound, diagnostics and continuation before adding images.
                let mut remaining = budget.saturating_sub(
                    1024 + parts.iter().chain(&sound).map(Part::cost).sum::<usize>(),
                );
                let mut stop = samples.budget_stop;
                for (i, (time, digest)) in samples.frames.iter().enumerate() {
                    let label = Part::Text(format!("Frame at {time:.3}s:"));
                    let image = Part::data(
                        "image/jpeg",
                        "frame.jpg",
                        load_blob(dir, digest, sample::MAX_FRAME).await?,
                    );
                    let cost = label.cost() + image.cost();
                    if cost > remaining {
                        stop = Some(i);
                        break;
                    }
                    remaining -= cost;
                    parts.extend([label, image]);
                }
                if let Some(n) = stop {
                    parts.push(Part::Notice(format!("Media budget reached after {n} frame(s); use a shorter range or standard resolution.")));
                }
                if let Some(error) = &samples.frame_error {
                    parts.push(Part::Notice(format!("Some frames unavailable: {error}")));
                }
                if !self.scan {
                    next = self.boundary(start, end, stop.unwrap_or(count));
                    if !self.original && !samples.frames.is_empty() {
                        parts.push(Part::Text(
                            "These are preview frames. For exact text, first call Read on this video with resolution=\"original\" and output=\"frames\". For a brief event use Read with scan=true. No shell or Python needed.".into(),
                        ));
                    }
                }
            } else if !samples.frames.is_empty() {
                // Only the first notice for a file is shown in the client.
                if matches!(sound.first(), Some(Part::Notice(_))) {
                    parts.append(&mut sound);
                }
                parts.push(Part::Notice(
                    "Video frames not sent: image input disabled.".into(),
                ));
            }
        }
        let requested_end = self.end_seconds.unwrap_or(info.duration).min(info.duration);
        if !self.scan && next > start && next + 1e-6 < requested_end {
            let rate = self.fps.map(|v| format!(", fps={v}")).unwrap_or_default();
            parts.push(Part::Text(format!("Continue with Read start_seconds={next:.6}, end_seconds={requested_end:.6}{rate} and the same output and resolution.")));
        }
        parts.extend(sound);
        Ok(parts)
    }

    async fn parts(
        &self,
        dir: &Path,
        input: Inputs,
        route: Route,
        budget: usize,
    ) -> Result<Vec<Part>> {
        if let Some(reason) = &self.failure {
            return Ok(vec![
                Part::Text(self.description()),
                Part::Notice(format!("Not sent: {reason}")),
            ]);
        }
        if self.mime == "application/pdf" {
            return self.pdf(dir, input, route, budget).await;
        }
        // M1 history and inline SDK media have a bounded original instead of
        // path samples. Never open a path supplied in an inline file name.
        let path = dir.join(&self.digest);
        let (original, probed) = if self.samples.is_none() {
            let bytes = load_blob(dir, &self.digest, MAX_BYTES).await?;
            (Some(bytes), sample::probe(&path, &self.mime).await.ok())
        } else {
            (None, None)
        };
        let info = self.samples.as_ref().map(|s| &s.info).or(probed.as_ref());
        let mime = match info {
            Some(i) if !i.video && self.mime == "video/webm" => "audio/webm",
            Some(i) if !i.video && self.mime.starts_with("video/") => "audio/mp4",
            _ => &self.mime,
        };
        let duration = info
            .map(|i| format!("{:.2}s", i.duration))
            .unwrap_or_else(|| "unknown".into());
        let mut parts = vec![Part::Text(format!(
            "{}; total duration {duration}.",
            self.description()
        ))];
        let mode = decide(input, route, mime, self.explicit() || original.is_none());
        if let (Delivery::Original, Some(bytes)) = (&mode, original) {
            if let Part::Text(summary) = &mut parts[0] {
                summary.push_str(" Entire original file follows.");
            }
            parts.push(Part::data(mime, &self.name, bytes));
            return Ok(parts);
        }
        if mode == Delivery::Note && mime.starts_with("audio/") && turn::voice()?.is_none() {
            parts.push(Part::Notice(transcript::SETUP.into()));
            return Ok(parts);
        }
        let generated;
        let samples = if let Some(samples) = &self.samples {
            samples
        } else {
            generated = self
                .sample(dir, &path, probed.context(DECODE_ERROR)?)
                .await?;
            &generated
        };
        if let Part::Text(summary) = &mut parts[0] {
            summary.push_str(" Read a range with start_seconds and end_seconds; omit start_seconds, end_seconds and fps for an overview.");
        }
        let remaining = budget.saturating_sub(parts[0].cost());
        parts.extend(self.sampled_parts(dir, samples, mode, remaining).await?);
        Ok(parts)
    }
}

pub(super) async fn resolve(
    dir: &Path,
    id: Uuid,
    model: &ModelConfig,
    route: Route,
    budget: usize,
) -> Result<(String, Vec<Part>, Vec<u32>)> {
    let meta = tokio::fs::read(dir.join(format!("{id}.json"))).await?;
    ensure!(
        Sha256::digest(&meta)[..16] == id.as_bytes()[..],
        "Stored media metadata was modified"
    );
    let snapshot: Snapshot = serde_json::from_slice(&meta)?;
    turn::remember(&snapshot);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        snapshot.parts(dir, Inputs::for_model(model), route, budget),
    )
    .await;
    let parts = match result {
        Ok(Ok(parts)) => return Ok((snapshot.name, parts, snapshot.missing_ocr_pages)),
        Ok(Err(e)) => vec![
            Part::Text(snapshot.description()),
            Part::Notice(format!("Not sent: {e}")),
        ],
        Err(_) => vec![
            Part::Text(snapshot.description()),
            Part::Notice("Not sent: decoding exceeded 30 seconds; select a smaller range.".into()),
        ],
    };
    Ok((snapshot.name, parts, Vec::new()))
}
