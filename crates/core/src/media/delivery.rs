use super::*;
use crate::native_engine::provider_manager::ModelConfig;
use crate::ocr::pdf;

pub(super) enum Part {
    Text(String),
    Data {
        mime: String,
        name: String,
        bytes: Vec<u8>,
    },
}
impl Part {
    fn data(mime: &str, name: &str, bytes: Vec<u8>) -> Self {
        Self::Data {
            mime: mime.into(),
            name: name.into(),
            bytes,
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
enum Delivery {
    Original,
    Pages,
    Text,
    Audio,
    Sample { frames: bool, audio: bool },
    Note,
}

/// The only capability/transport policy. Evaluate again on *each* send, not
/// at capture time: the history may predate a switch of model or protocol.
fn decide(model: &ModelConfig, route: Route, mime: &str, segment: bool) -> Delivery {
    let accepts = |kind| model.accepts(kind) == Some(true);
    let audio = accepts("audio")
        && matches!(
            route,
            Route::Codex | Route::Chat | Route::Gemini | Route::Responses
        );
    let frames = accepts("image")
        && route != Route::Other
        && model.image_mode.as_deref() != Some("ocr_text");
    if mime == "application/pdf" {
        if model.pdf_text_only || !accepts("pdf") || route == Route::Other {
            Delivery::Text
        } else if route == Route::Codex {
            if frames {
                Delivery::Pages
            } else {
                Delivery::Text
            }
        } else {
            Delivery::Original
        }
    } else if mime.starts_with("audio/") {
        if !audio {
            Delivery::Note
        } else if matches!(mime, "audio/wav" | "audio/mpeg") {
            Delivery::Original
        } else {
            Delivery::Audio
        }
    } else if route == Route::Gemini && accepts("video") && !segment {
        Delivery::Original
    } else if frames || audio {
        Delivery::Sample { frames, audio }
    } else {
        Delivery::Note
    }
}

impl Snapshot {
    fn description(&self) -> String {
        format!("{} ({}, {} bytes)", self.name, self.mime, self.size)
    }

    pub(super) fn segment(&self, duration: f64) -> Result<(f64, f64, usize)> {
        let start = self.start_seconds.unwrap_or(0.0);
        let explicit =
            self.start_seconds.is_some() || self.end_seconds.is_some() || self.fps.is_some();
        let mut end = self.end_seconds.unwrap_or(duration).min(duration);
        if explicit {
            end = end.min(start + 60.0);
        }
        ensure!(
            start >= 0. && start < end,
            "Use a start before the end and within the video duration"
        );
        let count = if let Some(fps) = self.fps {
            ensure!(
                fps > 0. && fps <= 5.,
                "Use fps greater than 0 and at most 5"
            );
            (((end - start) * fps).ceil() as usize).clamp(1, 12)
        } else {
            8
        };
        Ok((start, end, count))
    }

    async fn pdf(&self, path: &Path, bytes: Vec<u8>, mode: Delivery) -> Result<Vec<Part>> {
        let mut doc = pdf::load_structure(&bytes)
            .context("Cannot inspect PDF; use Read with pages")?
            .document;
        let total = doc.get_pages().len();
        let (first, last) = pdf::selected_pages(self.pages.as_deref(), total)?;
        let mut parts = vec![];
        if (mode != Delivery::Original || total > 20) && !self.read {
            if mode == Delivery::Text || total > 20 {
                let (sender, _events) = tokio::sync::mpsc::channel(64);
                let value = pdf::read_pdf(pdf::PdfReadRequest {
                    display_path: PathBuf::from(&self.name),
                    bytes,
                    pages: self.pages.as_deref(),
                    use_layout: true,
                    use_seal: None,
                    use_table: None,
                    use_formula: None,
                    service: crate::ocr::service().map(|s| s.as_ref()),
                    sender,
                    digest: Some(self.digest.clone()),
                    #[cfg(test)]
                    exchange: None,
                    #[cfg(test)]
                    admission: None,
                })
                .await?;
                return Ok(vec![Part::Text(
                    value["content"]
                        .as_str()
                        .unwrap_or("No extractable PDF text. Use Read with pages.")
                        .into(),
                )]);
            }
            let mut text = String::new();
            for page in first..=last {
                let extracted = pdf::extract_page(&doc, page as u32);
                text.push_str(&format!(
                    "\nPage {page}: {}",
                    if extracted.text.trim().is_empty() {
                        "[No embedded text; use Read for OCR.]"
                    } else {
                        &extracted.text
                    }
                ));
                if text.len() > 256 * 1024 {
                    text.truncate(text.floor_char_boundary(256 * 1024));
                    text.push_str("\n[PDF text truncated at 256 KiB; use Read with pages.]");
                    break;
                }
            }
            parts.push(Part::Text(text));
        }
        if mode == Delivery::Text || total > 20 {
            if total > 20 {
                parts.push(Part::Text(
                    "PDF exceeds 20 pages; sending selected text only.".into(),
                ));
            }
            return Ok(parts);
        }
        if mode == Delivery::Pages {
            for index in first..=last {
                match sample::page(path, index).await {
                    Ok(image) => {
                        parts.push(Part::Text(format!("Page {index}:")));
                        parts.push(Part::data("image/png", "page.png", image));
                    }
                    Err(_) => {
                        parts.push(Part::Text("PDF renderer unavailable. Graphics may be missing from the attached PDF.".into()));
                        break;
                    }
                }
                if index == last {
                    return Ok(parts);
                }
            }
        }
        let data = if first == 1 && last == total {
            bytes
        } else {
            let excluded: Vec<_> = (1..=total)
                .filter(|n| !(first..=last).contains(n))
                .map(|n| n as u32)
                .collect();
            doc.delete_pages(&excluded);
            doc.prune_objects();
            let mut data = vec![];
            doc.save_to(&mut data)?;
            data
        };
        let name = Path::new(&self.name)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| s.to_lowercase().ends_with(".pdf"))
            .unwrap_or("document.pdf");
        parts.push(Part::data("application/pdf", name, data));
        Ok(parts)
    }

    async fn parts(
        &self,
        model: &ModelConfig,
        route: Route,
        path: &Path,
        bytes: Vec<u8>,
    ) -> Result<Vec<Part>> {
        let info = if self.mime == "application/pdf" {
            None
        } else {
            sample::probe(path, &self.mime).await.ok()
        };
        let mime = match info.as_ref() {
            Some(i) if !i.video && self.mime == "video/webm" => "audio/webm",
            Some(i) if !i.video && self.mime.starts_with("video/") => "audio/mp4",
            _ => &self.mime,
        };
        let mode = decide(
            model,
            route,
            mime,
            self.start_seconds.is_some() || self.end_seconds.is_some() || self.fps.is_some(),
        );
        if mime == "application/pdf" {
            return self.pdf(path, bytes, mode).await;
        }
        let duration = info
            .as_ref()
            .map(|i| format!("{:.2}s", i.duration))
            .unwrap_or_else(|| "unknown".into());
        let mut parts = vec![Part::Text(format!(
            "{}; duration {duration}.",
            self.description()
        ))];
        const INSTALL: &str = "Cannot decode this file. Install ffmpeg (including ffprobe) on PATH or inspect it with other tools.";
        match mode {
            Delivery::Original => parts.push(Part::data(mime, &self.name, bytes)),
            Delivery::Note => {
                let note = if info.is_none() {
                    INSTALL
                } else {
                    "Media not supported by the current model or route. Use other tools to inspect the file."
                };
                parts.push(Part::Text(note.into()));
            }
            Delivery::Audio => match sample::audio(path, &self.mime, 0., 300.).await {
                Ok(wav) => {
                    parts.push(Part::Text(
                        "Converted to WAV (first 300 seconds maximum).".into(),
                    ));
                    parts.push(Part::data("audio/wav", "audio.wav", wav));
                }
                Err(_) => parts.push(Part::Text(INSTALL.into())),
            },
            Delivery::Sample { frames, audio } => {
                let Some(info) = info else {
                    parts.push(Part::Text(INSTALL.into()));
                    return Ok(parts);
                };
                let (start, end, count) = self.segment(info.duration)?;
                parts.push(Part::Text(format!(
                    "Source {:.2} fps, has audio: {}. Range {start:.2}–{end:.2}s. \
                     Use Read with start_seconds, end_seconds and fps for another segment.",
                    info.fps, info.audio
                )));
                let mut sampled = 0;
                if frames {
                    for n in 0..count {
                        let t = start + (n as f64 + 0.5) * (end - start) / count as f64;
                        if let Ok(jpeg) = sample::frame(path, &self.mime, t).await {
                            sampled += 1;
                            parts.push(Part::Text(format!("Frame at {t:.3}s:")));
                            parts.push(Part::data("image/jpeg", "frame.jpg", jpeg));
                        } else if n == 0 {
                            parts.push(Part::Text(INSTALL.into()));
                            break;
                        }
                    }
                } else {
                    parts.push(Part::Text(
                        "Model does not receive images; video frames omitted.".into(),
                    ));
                }
                parts.push(Part::Text(format!(
                    "Sampled {sampled} of {count} evenly spaced frames."
                )));
                if audio && info.audio {
                    let len = (end - start).min(60.);
                    match sample::audio(path, &self.mime, start, len).await {
                        Ok(wav) => {
                            parts
                                .push(Part::Text(format!("Audio {start:.2}–{:.2}s:", start + len)));
                            parts.push(Part::data("audio/wav", "segment.wav", wav));
                        }
                        Err(_) => parts.push(Part::Text(INSTALL.into())),
                    }
                }
            }
            Delivery::Text | Delivery::Pages => unreachable!("PDF handled above"),
        }
        Ok(parts)
    }
}

pub(super) async fn resolve(
    dir: &Path,
    id: Uuid,
    model: &ModelConfig,
    route: Route,
) -> Result<Vec<Part>> {
    let meta = tokio::fs::read(dir.join(format!("{id}.json"))).await?;
    let snapshot: Snapshot = serde_json::from_slice(&meta)?;
    ensure!(
        snapshot.digest.len() == 64 && snapshot.digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid media digest"
    );
    let path = dir.join(&snapshot.digest);
    let bytes = tokio::fs::read(&path).await?;
    ensure!(
        bytes.len() <= MAX_BYTES && format!("{:x}", Sha256::digest(&bytes)) == snapshot.digest,
        "Stored media was modified"
    );
    let mut result = if snapshot.mime == "application/pdf" {
        vec![Part::Text(snapshot.description())]
    } else {
        vec![]
    };
    match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        snapshot.parts(model, route, &path, bytes),
    )
    .await
    {
        Ok(Ok(parts)) => result.extend(parts),
        Ok(Err(e)) => result.push(Part::Text(format!("{}: {e}", snapshot.description()))),
        Err(_) => result.push(Part::Text(format!(
            "{}: decoding exceeded 30 seconds; request a smaller segment.",
            snapshot.description()
        ))),
    }
    Ok(result)
}
