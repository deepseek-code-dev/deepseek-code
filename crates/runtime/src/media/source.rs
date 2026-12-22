//! Capture samples while the authorized source is available, independently of
//! today's model. Only metadata and content-addressed output enter history.
use super::*;
use std::time::Duration;
use tokio::io::AsyncReadExt;

const MAX_SOURCE: u64 = 8 * 1024 * 1024 * 1024;
pub(super) const DECODE_ERROR: &str =
    "Cannot decode media. Install ffmpeg and ffprobe or check the file.";

#[derive(Serialize, Deserialize)]
pub(super) struct Samples {
    pub info: sample::Info,
    pub frames: Vec<(f64, String)>,
    pub audio: Option<String>,
    #[serde(default)]
    pub scan: Option<scan::Report>,
    #[serde(default)]
    pub budget_stop: Option<usize>,
    #[serde(default)]
    pub frame_error: Option<String>,
}

impl Snapshot {
    pub(super) fn explicit(&self) -> bool {
        self.start_seconds.is_some() || self.end_seconds.is_some() || self.fps.is_some()
    }

    // Keep the requested cadence on the first page instead of spreading its
    // twelve frames over the entire range. A final short interval is clipped.
    pub(super) fn boundary(&self, start: f64, end: f64, n: usize) -> f64 {
        let step = self.fps.map_or((end - start) / 8., |fps| 1. / fps);
        (start + n as f64 * step).min(end)
    }

    pub(super) async fn sample(
        &self,
        dir: &Path,
        path: &Path,
        info: sample::Info,
    ) -> Result<Samples> {
        ensure!(
            info.duration <= 24. * 3600.,
            "Media duration exceeds 24 hours"
        );
        let (start, end, count) = self.segment(info.duration)?;
        ensure!(
            info.video || (!self.scan && self.output != Output::Frames),
            "No video stream in this file"
        );
        let scan = if self.scan {
            Some(scan::run(dir, path, self, start, end).await?)
        } else {
            None
        };
        let mut frames = Vec::new();
        let mut budget_stop = None;
        let mut frame_error = None;
        if info.video && self.output != Output::Audio {
            let times = match &scan {
                Some(report) => report.times(),
                None => (0..count)
                    .map(|n| {
                        let from = self.boundary(start, end, n);
                        let to = self.boundary(start, end, n + 1);
                        // Seeking rounds forward. In a one-frame interval even
                        // the midpoint can land on the next frame, outside it.
                        if self.explicit() && (to - from) * info.fps <= 1. + 1e-6 {
                            from
                        } else {
                            (from + to) / 2.
                        }
                    })
                    .collect(),
            };
            let mut remaining = MAX_BYTES;
            let range = self.explicit() && !self.scan;
            for (n, time) in times.into_iter().enumerate() {
                // Compare at the decoder's microsecond precision. A seek at
                // 1.525 can return 1.550 as 1.5499999999999998 after adding PTS.
                if range && frames.last().is_some_and(|&(t, _)| t >= time - 1e-6) {
                    continue;
                }
                match sample::frame(path, &self.mime, time, self.original).await {
                    Ok((actual, _)) if range && actual >= end - 1e-6 => {
                        if frames.is_empty() {
                            frame_error = Some("No frame in this range; widen the range.".into());
                        }
                        break;
                    }
                    Ok((actual, jpeg)) if jpeg.len() <= remaining => {
                        remaining -= jpeg.len();
                        frames.push((actual, blob(dir, &jpeg)?));
                    }
                    Ok(_) => {
                        budget_stop = Some(n);
                        break;
                    }
                    Err(error) => {
                        frame_error = Some(if error.downcast_ref::<std::io::Error>().is_some() {
                            DECODE_ERROR.into()
                        } else {
                            error.to_string()
                        });
                    }
                }
            }
        }
        let mut audio = None;
        if info.audio && self.output != Output::Frames && !self.scan {
            let len = (end - start).min(if info.video { 60. } else { 300. });
            if let Ok(wav) = sample::audio(path, &self.mime, start, len).await {
                audio = Some(blob(dir, &wav)?);
            }
        }
        Ok(Samples {
            info,
            frames,
            audio,
            scan,
            budget_stop,
            frame_error,
        })
    }

    pub(super) fn unchanged(&self, path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|m| {
            m.is_file() && m.len() == self.size && m.modified().ok() == self.modified
        })
    }

    async fn capture(&mut self, dir: &Path, path: &Path) -> Result<()> {
        let pdf = self.mime == "application/pdf";
        if pdf {
            ensure!(self.size <= MAX_PDF_BYTES as u64, "PDF exceeds 128 MiB");
        } else {
            ensure!(self.size <= MAX_SOURCE, "Media exceeds 8 GiB");
        }
        ensure!(
            !self.mime.starts_with("audio/") || (!self.scan && self.output != Output::Frames),
            "No video stream in this file"
        );
        if pdf
            || (self.mime.starts_with("audio/")
                && self.size <= MAX_BYTES as u64
                && !self.explicit())
        {
            let mut bytes = Vec::new();
            tokio::fs::File::open(path)
                .await?
                .take(self.size + 1)
                .read_to_end(&mut bytes)
                .await?;
            ensure!(
                bytes.len() as u64 == self.size && detect(&bytes) == Some(self.mime.as_str()),
                "Attachment changed"
            );
            self.digest = blob(dir, &bytes)?;
        } else {
            let info = sample::probe(path, &self.mime)
                .await
                .context(DECODE_ERROR)?;
            self.samples = Some(self.sample(dir, path, info).await?);
        }
        ensure!(
            self.unchanged(path),
            "Original media is gone or changed; reattach it"
        );
        Ok(())
    }
}

async fn capture(dir: PathBuf, path: &Path, args: Option<&Value>) -> Result<Value> {
    let path = path.canonicalize()?;
    crate::runtime::ensure_account_allows(&path)?;
    let meta = fs::metadata(&path)?;
    ensure!(meta.is_file(), "Not a regular file");
    let mime = sniff_file(&path)
        .filter(|m| !m.starts_with("image/"))
        .context("Unrecognized media signature")?;
    let mut snapshot = Snapshot::new(&path.to_string_lossy(), mime, meta.len(), args);
    if let Some(args) = args {
        ensure!(
            args["output"].is_null()
                || serde_json::from_value::<Output>(args["output"].clone()).is_ok(),
            "Use output=frames, audio or both"
        );
        ensure!(
            args["resolution"].is_null()
                || matches!(args["resolution"].as_str(), Some("original" | "standard")),
            "Use resolution=original or standard"
        );
        ensure!(
            !snapshot.scan || snapshot.output != Output::Audio,
            "A video scan returns frames, not audio"
        );
    }
    snapshot.modified = Some(meta.modified()?);
    fs::create_dir_all(&dir)?;
    let seconds = if snapshot.scan { 50 } else { 30 };
    match tokio::time::timeout(Duration::from_secs(seconds), snapshot.capture(&dir, &path)).await {
        Ok(Ok(())) => (),
        Ok(Err(e)) => snapshot.failure = Some(e.to_string()),
        Err(_) => {
            snapshot.failure = Some(format!(
                "Decoding exceeded {seconds} seconds; select a shorter segment."
            ))
        }
    }
    snapshot.save(&dir)
}

/// Only for a path selected by the user (never an SDK or history field).
pub async fn from_path(path: &Path) -> Result<Value> {
    capture(root()?, path, None).await
}

pub(crate) fn read_path<'a>(
    path: &'a Path,
    args: &'a Value,
) -> futures::future::BoxFuture<'a, Result<Value>> {
    Box::pin(async move {
        validate_segment(path, args)?;
        let block = capture(root()?, path, Some(args)).await?;
        Ok(json!({"content":marker(&block)?}))
    })
}

// The public synchronous Read entry can itself be called inside a runtime.
// Keep the decoder on a separate current-thread executor in this case only.
pub(crate) fn read_path_sync(path: &Path, args: &Value) -> Result<Value> {
    validate_segment(path, args)?;
    let dir = root()?;
    crate::runtime::ensure_account_allows(path)?;
    std::thread::scope(|s| {
        s.spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let block = rt.block_on(capture(dir, path, Some(args)))?;
            Ok(json!({"content":marker(&block)?}))
        })
        .join()
        .map_err(|_| anyhow::anyhow!("Media reader stopped"))?
    })
}
