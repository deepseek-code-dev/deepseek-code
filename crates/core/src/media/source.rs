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
}

impl Snapshot {
    pub(super) fn explicit(&self) -> bool {
        self.start_seconds.is_some() || self.end_seconds.is_some() || self.fps.is_some()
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
        let mut frames = Vec::new();
        if info.video {
            for n in 0..count {
                let time = start + (n as f64 + 0.5) * (end - start) / count as f64;
                if let Ok(jpeg) = sample::frame(path, &self.mime, time).await {
                    frames.push((time, blob(dir, &jpeg)?));
                }
            }
        }
        let mut audio = None;
        if info.audio {
            let len = (end - start).min(if info.video { 60. } else { 300. });
            if let Ok(wav) = sample::audio(path, &self.mime, start, len).await {
                audio = Some(blob(dir, &wav)?);
            }
        }
        Ok(Samples {
            info,
            frames,
            audio,
        })
    }

    fn unchanged(&self, path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|m| {
            m.is_file() && m.len() == self.size && m.modified().ok() == self.modified
        })
    }

    // A small original is useful on native video transports only. A changed
    // or deleted source never replaces the captured frames on replay.
    pub(super) async fn native_video(&self) -> Option<Vec<u8>> {
        let path = Path::new(&self.name);
        if self.size > MAX_BYTES as u64
            || self.modified.is_none()
            || !crate::runtime::account_allows(path)
            || path.canonicalize().ok()? != path
            || !self.unchanged(path)
        {
            return None;
        }
        let mut bytes = Vec::new();
        tokio::fs::File::open(path)
            .await
            .ok()?
            .take(self.size + 1)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        (self.unchanged(path)
            && bytes.len() as u64 == self.size
            && detect(&bytes) == Some(self.mime.as_str()))
        .then_some(bytes)
    }

    async fn capture(&mut self, dir: &Path, path: &Path) -> Result<()> {
        let pdf = self.mime == "application/pdf";
        if pdf {
            ensure!(self.size <= MAX_PDF_BYTES as u64, "PDF exceeds 128 MiB");
        } else {
            ensure!(self.size <= MAX_SOURCE, "Media exceeds 8 GiB");
        }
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
    snapshot.modified = Some(meta.modified()?);
    fs::create_dir_all(&dir)?;
    match tokio::time::timeout(Duration::from_secs(30), snapshot.capture(&dir, &path)).await {
        Ok(Ok(())) => (),
        Ok(Err(e)) => snapshot.failure = Some(e.to_string()),
        Err(_) => {
            snapshot.failure =
                Some("Decoding exceeded 30 seconds; select a shorter segment.".into())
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
