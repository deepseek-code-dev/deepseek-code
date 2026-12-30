//! Per-call recovery files, independent of the head/tail capture and managed task logs.
use sha2::{Digest, Sha256};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
use tempfile::NamedTempFile;

pub(crate) const DISK_CAP: usize = 64 * 1024 * 1024;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedStream {
    pub(crate) file: String,
    pub(crate) bytes: usize,
    pub(crate) capped: bool,
    #[serde(default)]
    pub(crate) sha256: Option<String>,
}

struct Stream {
    directory: PathBuf,
    cap: usize,
    total: usize,
    prefix: Vec<u8>,
    overlap: Vec<u8>,
    file: Option<NamedTempFile>,
    digest: Sha256,
}

impl Stream {
    // Recovery files contain the original bytes, not the scrubbed preview.
    // Drop this stream entirely if a login route straddles two pipe reads.
    fn has_login_route(&mut self, bytes: &[u8]) -> bool {
        const OVERLAP: usize = 24;
        static ROUTE: std::sync::LazyLock<regex::bytes::Regex> = std::sync::LazyLock::new(|| {
            regex::bytes::Regex::new(
                r"(?i-u)/(?:magic[-_]?(?:link|login)|login[-_]?link|sign[-_]?in[-_]?link)[?#/]",
            )
            .unwrap()
        });
        self.overlap
            .extend_from_slice(&bytes[..bytes.len().min(OVERLAP)]);
        if ROUTE.is_match(&self.overlap) || (bytes.len() > OVERLAP && ROUTE.is_match(bytes)) {
            return true;
        }
        if bytes.len() >= OVERLAP {
            self.overlap.clear();
            self.overlap
                .extend_from_slice(&bytes[bytes.len() - OVERLAP..]);
        } else if self.overlap.len() > OVERLAP {
            self.overlap.drain(..self.overlap.len() - OVERLAP);
        }
        false
    }

    fn open(&mut self) -> io::Result<&mut NamedTempFile> {
        if self.file.is_none() {
            std::fs::create_dir_all(&self.directory)?;
            let mut file = tempfile::Builder::new()
                .prefix("bash-")
                .suffix(".txt")
                .tempfile_in(&self.directory)?;
            file.write_all(&self.prefix)?;
            self.digest.update(&self.prefix);
            self.prefix.clear();
            self.file = Some(file);
        }
        Ok(self.file.as_mut().unwrap())
    }

    fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        let keep = bytes.len().min(self.cap.saturating_sub(self.total));
        self.total = self.total.saturating_add(bytes.len());
        if keep != 0 {
            // An ordinary uncut result never needs a temporary file.
            if self.file.is_none()
                && self.prefix.len() + keep <= crate::performance::MODEL_TOOL_OUTPUT_BYTES
            {
                self.prefix.extend_from_slice(&bytes[..keep]);
            } else {
                self.open()?.write_all(&bytes[..keep])?;
                self.digest.update(&bytes[..keep]);
            }
        }
        Ok(())
    }

    fn save(mut self) -> io::Result<SavedStream> {
        self.open()?;
        let (_, path) = self.file.unwrap().keep()?;
        Ok(SavedStream {
            file: path.file_name().unwrap().to_str().unwrap().to_owned(),
            bytes: self.total.min(self.cap),
            capped: self.total > self.cap,
            sha256: Some(format!("{:x}", self.digest.finalize())),
        })
    }
}

type Slot = Mutex<Option<Stream>>;

// Pipe readers can outlive the foreground call on promotion. They must not
// keep its temporary files alive or continue spooling once it returns.
#[derive(Clone, Default)]
pub(super) struct Writer(Weak<Slot>);

impl Writer {
    pub(super) fn push(&self, bytes: &[u8]) {
        if let Some(slot) = self.0.upgrade() {
            let mut slot = slot.lock().unwrap();
            let Some(stream) = slot.as_mut() else { return };
            if stream.has_login_route(bytes) {
                *slot = None;
            } else if let Err(error) = stream.push(bytes) {
                tracing::warn!(%error, "Could not spool Bash output");
                *slot = None;
            }
        }
    }
}

tokio::task_local! { static WRITERS: [Writer; 2]; }

pub(super) fn writers() -> [Writer; 2] {
    WRITERS.try_with(Clone::clone).unwrap_or_default()
}

pub(super) fn inherit<F: std::future::Future>(
    future: F,
) -> impl std::future::Future<Output = F::Output> {
    WRITERS.scope(writers(), future)
}

pub(crate) struct Pending([Arc<Slot>; 2]);

impl Pending {
    pub(crate) fn new(root: &Path, cap: usize) -> Self {
        Self(std::array::from_fn(|_| {
            Arc::new(Mutex::new(Some(Stream {
                directory: root.join("cache/tool-outputs"),
                cap,
                total: 0,
                prefix: Vec::new(),
                overlap: Vec::new(),
                file: None,
                digest: Sha256::new(),
            })))
        }))
    }

    pub(crate) async fn scope<F: std::future::Future>(&self, future: F) -> F::Output {
        WRITERS
            .scope(self.0.each_ref().map(|s| Writer(Arc::downgrade(s))), future)
            .await
    }

    pub(crate) fn save(self) -> [Option<SavedStream>; 2] {
        self.0.map(|slot| {
            let stream = slot.lock().unwrap().take().filter(|s| s.total > 0)?;
            stream
                .save()
                .inspect_err(|e| tracing::warn!(%e, "Could not save Bash output"))
                .ok()
        })
    }
}

#[tokio::test]
async fn login_link_split_across_pipe_reads_discards_only_the_affected_spill() {
    let root = tempfile::tempdir().unwrap();
    let pending = Pending::new(root.path(), DISK_CAP);
    pending
        .scope(async {
            let [out, err] = writers();
            out.push(&vec![b'x'; crate::performance::MODEL_TOOL_OUTPUT_BYTES + 1]);
            for byte in b"\xff https://example.test/a/Magic-Link#fixture" {
                out.push(&[*byte]);
            }
            err.push(b"unrelated");
        })
        .await;
    let [out, err] = pending.save();
    assert!(out.is_none());
    let dir = root.path().join("cache/tool-outputs");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(
        std::fs::read(dir.join(err.unwrap().file)).unwrap(),
        b"unrelated"
    );
}
