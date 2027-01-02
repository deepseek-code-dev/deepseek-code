//! Only explicit setup downloads, and every load checks the files again.
use crate::{check_cancel, Engine, MODEL};
use anyhow::{ensure, Context, Result};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;

const TINY_URL: &str = "https://raw.githubusercontent.com/dkaraush/tinyasr/c2e03f26442ab2e4b9e14c3919a85eede2f86d84/models";
const WHISPER_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1";

const QWEN_URL: &str =
    "https://huggingface.co/handy-computer/Qwen3-ASR-0.6B-gguf/resolve/e4e16599b900eb0cb36e524514756bb92eb092b7";

const QWEN_LARGE_URL: &str =
    "https://huggingface.co/handy-computer/Qwen3-ASR-1.7B-gguf/resolve/0e0a596e3959c3f3f2ab7d443a5b6f0f4a4bba6f";

#[derive(Clone, Copy, PartialEq)]
struct Fingerprint {
    size: u64,
    sha256: &'static str,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Asset {
    name: &'static str,
    gzip: Option<Fingerprint>,
    raw: Fingerprint,
}

pub(super) const QWEN: Asset = Asset {
    name: "Qwen3-ASR-0.6B-Q8_0.gguf",
    gzip: None,
    raw: Fingerprint {
        size: 850_423_456,
        sha256: "f081b2d5e23bd669d92cc331d722a8a0681943b8e6f34b48996fd5c319b5acd8",
    },
};

pub(super) const QWEN_LARGE: Asset = Asset {
    name: "Qwen3-ASR-1.7B-Q5_K_M.gguf",
    gzip: None,
    raw: Fingerprint {
        size: 1_517_290_464,
        sha256: "034c557fe92ff8fcd9a9c041cbdaad347be0a86a58d3a348f63cf3f0180879d0",
    },
};

pub(super) const WHISPER: Asset = Asset {
    name: MODEL,
    gzip: None,
    raw: Fingerprint {
        size: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
    },
};
pub(super) const ZH: Asset = Asset {
    name: "zh.tzf",
    gzip: Some(Fingerprint {
        size: 37_248_441,
        sha256: "5c381dab6ed388ac485c957835e3fe0d67edaebf00c98163b0666dabab478eea",
    }),
    raw: Fingerprint {
        size: 49_852_403,
        sha256: "77e634e6b16298862169df056b9f279dc9d4fd13f982eccc4f690c86a35e1bdd",
    },
};
pub(super) const EN: Asset = Asset {
    name: "en-es-it-pt.tzf",
    gzip: Some(Fingerprint {
        size: 32_201_841,
        sha256: "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20",
    }),
    raw: Fingerprint {
        size: 36_923_569,
        sha256: "93d31b5893148bc52012611ad0075fd84d1b51eee5b32bac8fca39fa1c8afdf3",
    },
};
pub(super) const VAD: Asset = Asset {
    name: "silero_vad.onnx",
    gzip: Some(Fingerprint {
        size: 1_936_861,
        sha256: "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
    }),
    raw: Fingerprint {
        size: 2_204_103,
        sha256: "f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31",
    },
};
pub(super) const LID: Asset = Asset {
    name: "tinylid.bin",
    gzip: Some(Fingerprint {
        size: 3_878_012,
        sha256: "3c5a84e8ef21c8245f07a9fe1f3ea2c0bf1366b2a2db7ecc26668d491ecf8e79",
    }),
    raw: Fingerprint {
        size: 4_443_098,
        sha256: "fd4535843d26625a3267b5ca269e145007c62188da718672930bb409653e64bc",
    },
};

impl Fingerprint {
    fn read(self, path: &Path, cancel: &AtomicBool) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(self.size as usize);
        self.check(path, cancel, |chunk| bytes.extend_from_slice(chunk))?;
        Ok(bytes)
    }

    fn check(self, path: &Path, cancel: &AtomicBool, mut keep: impl FnMut(&[u8])) -> Result<()> {
        let mut file = std::fs::File::open(path)?;
        ensure!(
            file.metadata()?.len() == self.size,
            "Wrong speech model size"
        );
        let mut chunk = vec![0; 256 * 1024];
        let mut left = self.size as usize;
        let mut hash = Sha256::new();
        while left > 0 {
            check_cancel(cancel)?;
            let part = &mut chunk[..left.min(256 * 1024)];
            file.read_exact(part)?;
            hash.update(&*part);
            keep(part);
            left -= part.len();
        }
        ensure!(
            format!("{:x}", hash.finalize()) == self.sha256,
            "Speech model SHA-256 mismatch"
        );
        Ok(())
    }
}

impl Asset {
    fn invalid(self) -> String {
        format!(
            "Missing or invalid {}; install the voice model again",
            self.name
        )
    }

    pub(super) fn load(self, dir: &Path, cancel: &AtomicBool) -> Result<Vec<u8>> {
        self.raw
            .read(&dir.join(self.name), cancel)
            .with_context(|| self.invalid())
    }

    pub(super) fn exists(self, dir: &Path) -> bool {
        dir.join(self.name).is_file()
    }

    /// For models too large to hold twice: check the file, then map it.
    pub(super) fn verify(self, dir: &Path, cancel: &AtomicBool) -> Result<PathBuf> {
        let path = dir.join(self.name);
        self.raw
            .check(&path, cancel, |_| ())
            .with_context(|| self.invalid())?;
        Ok(path)
    }

    // Never publish from a detached blocking task. Dropping setup, even during
    // expansion, drops its temporary files instead of replacing the old model.
    fn stage(self, download: NamedTempFile) -> Result<NamedTempFile> {
        let never = AtomicBool::new(false);
        let raw = if let Some(gzip) = self.gzip {
            let verified = gzip.read(download.path(), &never)?;
            let mut raw = NamedTempFile::new_in(download.path().parent().unwrap())?;
            self.expand(&verified, &mut raw)?;
            raw
        } else {
            download
        };
        raw.as_file().sync_all()?;
        self.raw.check(raw.path(), &never, |_| ())?;
        Ok(raw)
    }

    /// The detector of speech comes with the program: talking in a terminal
    /// needs nothing else.
    pub(super) fn detector() -> Result<Vec<u8>> {
        let mut raw = Vec::with_capacity(VAD.raw.size as usize);
        VAD.expand(include_bytes!("../assets/silero_vad.onnx.gz"), &mut raw)?;
        Ok(raw)
    }

    fn expand(self, gzip: &[u8], out: &mut impl io::Write) -> Result<()> {
        let mut decoded = GzDecoder::new(gzip).take(self.raw.size + 1);
        ensure!(
            io::copy(&mut decoded, out)? == self.raw.size,
            "Wrong expanded model size"
        );
        Ok(())
    }

    async fn install(self, dir: &Path) -> Result<()> {
        let path = dir.join(self.name);
        let check = path.clone();
        if tokio::task::spawn_blocking(move || {
            self.raw
                .check(&check, &AtomicBool::new(false), |_| ())
                .is_ok()
        })
        .await?
        {
            return Ok(());
        }
        let url = if self.gzip.is_some() {
            format!("{TINY_URL}/{}.gz", self.name)
        } else {
            let base = if self.name == QWEN.name {
                QWEN_URL
            } else if self.name == QWEN_LARGE.name {
                QWEN_LARGE_URL
            } else {
                WHISPER_URL
            };
            format!("{base}/{}", self.name)
        };
        let mut response = reqwest::Client::builder()
            .https_only(true)
            .no_gzip()
            .timeout(std::time::Duration::from_secs(1800))
            .build()?
            .get(url)
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|e| e.without_url())?
            .error_for_status()
            .map_err(|e| e.without_url())?;
        let (file, temp) = NamedTempFile::new_in(dir)?.into_parts();
        let mut file = tokio::fs::File::from_std(file);
        let mut remaining = self.gzip.unwrap_or(self.raw).size;
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .context("Speech model download too large")?;
            file.write_all(&chunk).await?;
        }
        ensure!(remaining == 0, "Incomplete speech model download");
        file.flush().await?;
        let download = NamedTempFile::from_parts(file.into_std().await, temp);
        let ready = tokio::task::spawn_blocking(move || self.stage(download)).await??;
        ready.persist(path)?;
        Ok(())
    }
}

impl Engine {
    /// Install only missing or invalid assets. Existing, verified files need no network.
    pub async fn install(self, dir: &Path) -> Result<()> {
        tokio::fs::create_dir_all(dir).await?;
        let files: &[Asset] = match self {
            Self::Whisper => &[WHISPER],
            // Calls also need the small models, for turns and live drafts.
            Self::Qwen => &[VAD, LID, ZH, EN, QWEN],
            Self::QwenLarge => &[VAD, LID, ZH, EN, QWEN_LARGE],
            Self::TinyAsr => &[VAD, LID, ZH, EN],
        };
        for file in files {
            file.install(dir)
                .await
                .map_err(|e| anyhow::anyhow!("Could not install {}: {e:#}", file.name))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const GZ: &[u8] =
        b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\x03+K\xcc\xc9L\x01\x00\xff5\x07\x8c\x05\x00\x00\x00";
    const TEST: Asset = Asset {
        name: "test",
        gzip: Some(Fingerprint {
            size: 25,
            sha256: "25cba4b0c484622a7715f7e48201a68955a981b41304ac0855c20f16be5d6902",
        }),
        raw: Fingerprint {
            size: 5,
            sha256: "ec654fac9599f62e79e2706abef23dfb7c07c08185aa86db4d8695f0b718d1b3",
        },
    };

    #[test]
    fn checks_both_sizes_and_hashes_before_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join(TEST.name);
        std::fs::write(&target, b"old").unwrap();
        let stage = |asset: Asset, bytes: &[u8]| {
            let mut temp = NamedTempFile::new_in(dir.path()).unwrap();
            temp.write_all(bytes).unwrap();
            asset.stage(temp)
        };
        assert!(stage(TEST, &GZ[..24]).is_err());
        let mut changed = GZ.to_vec();
        changed[4] ^= 1; // mtime: the expanded bytes are still correct
        assert!(stage(TEST, &changed).is_err());
        for raw in [
            Fingerprint {
                size: 3,
                ..TEST.raw
            },
            Fingerprint {
                sha256: "wrong",
                ..TEST.raw
            },
        ] {
            assert!(stage(Asset { raw, ..TEST }, GZ).is_err());
        }
        drop(stage(TEST, GZ).unwrap()); // cancelled after verification
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
        stage(TEST, GZ).unwrap().persist(&target).unwrap();
        assert_eq!(std::fs::read(target).unwrap(), b"valid");
    }

    #[test]
    fn dropping_recognition_interrupts_model_verification() {
        let mut raw = NamedTempFile::new().unwrap();
        raw.write_all(b"valid").unwrap();
        let request = crate::CancelOnDrop::default();
        let cancel = request.0.clone();
        drop(request);
        let err = TEST.raw.read(raw.path(), &cancel).unwrap_err();
        assert!(err.to_string().contains("cancelled"));
    }

    #[test]
    fn disk_full_during_expansion_is_an_error() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let error = TEST.expand(GZ, &mut Full).unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::StorageFull
        );
    }
}
