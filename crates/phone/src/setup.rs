//! Only `setup` can use the network. The Linux release is a static ggml
//! build, not the Windows runtime-dispatched CPU package.
use anyhow::{ensure, Context, Result};
use deepseek_code_asr::PhoneAsr;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;

struct Asset {
    name: &'static str,
    size: u64,
    hash: &'static str,
}
const RELEASE: Asset = Asset {
    name: "speech-0.21.0-linux-x64-cpu.zip",
    size: 8_044_654,
    hash: "a73615c7219e5926743d4eea4336ddf067781f3aa94a6595168451b4c0f8c691",
};
const WORKER: Asset = Asset {
    name: "speech",
    size: 11_917_392,
    hash: "fb4ed0b3dc0ce907f40fcfe82f61be036cd72f0e45f8f88033f4f4232f26a021",
};
/// Q8_0 is slower than speech on computers with a single memory channel, and
/// Q4_K is misheard more often.
const MODEL: Asset = Asset {
    name: "Qwen3-TTS-12Hz-0.6B-CustomVoice-Q5_K.gguf",
    size: 873_894_144,
    hash: "4bb9ba9e822ab614798c416c7f0187994f349be41221966fa911aca24f237930",
};

pub fn supported() -> Result<()> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
    if std::is_x86_feature_detected!("avx2")
        && std::is_x86_feature_detected!("f16c")
        && std::is_x86_feature_detected!("fma")
    {
        return Ok(());
    }
    anyhow::bail!("phone speech worker unavailable: speech.cpp 0.21.0 requires Linux x86-64 glibc 2.34+, AVX2, FMA and F16C")
}

impl Asset {
    fn verify(&self, path: &Path) -> Result<()> {
        let file = File::open(path)?;
        ensure!(
            file.metadata()?.len() == self.size,
            "invalid size: {}",
            self.name
        );
        let mut hash = Sha256::new();
        std::io::copy(&mut file.take(self.size + 1), &mut hash)?;
        ensure!(
            format!("{:x}", hash.finalize()) == self.hash,
            "invalid SHA-256: {}",
            self.name
        );
        Ok(())
    }

    async fn fetch(&self, dir: &Path, base: &str) -> Result<NamedTempFile> {
        let mut response = reqwest::Client::builder()
            .https_only(true)
            .timeout(Duration::from_secs(900))
            .build()?
            .get(format!("{base}/{}", self.name))
            .send()
            .await
            .map_err(|e| e.without_url())?
            .error_for_status()
            .map_err(|e| e.without_url())?;
        let (file, path) = NamedTempFile::new_in(dir)?.into_parts();
        let mut out = tokio::fs::File::from_std(file);
        let mut remaining = self.size;
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .context("oversized speech download")?;
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        let file = NamedTempFile::from_parts(out.into_std().await, path);
        self.verify(file.path())?;
        Ok(file)
    }
}

pub async fn setup(dir: &Path) -> Result<()> {
    supported()?;
    std::fs::create_dir_all(dir)?;
    let binary = dir.join(WORKER.name);
    if WORKER.verify(&binary).is_err() {
        let zip = RELEASE
            .fetch(
                dir,
                "https://github.com/nyosegawa/speech.cpp/releases/download/v0.21.0",
            )
            .await?;
        let mut archive = zip::ZipArchive::new(zip.reopen()?)?;
        let mut executable = NamedTempFile::new_in(dir)?;
        std::io::copy(
            &mut archive.by_name(WORKER.name)?.take(WORKER.size + 1),
            &mut executable,
        )?;
        executable.flush()?;
        WORKER.verify(executable.path())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            executable
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o700))?;
        }
        executable.persist(binary)?;
    }
    if MODEL.verify(&dir.join(MODEL.name)).is_err() {
        MODEL.fetch(dir,"https://huggingface.co/sakasegawa/Qwen3-TTS-12Hz-0.6B-CustomVoice-GGUF/resolve/fd9df9364613a92a86b4137074bc281204823033").await?.persist(dir.join(MODEL.name))?;
    }
    PhoneAsr::install(dir).await
}

pub(crate) fn command(dir: &Path) -> Result<tokio::process::Command> {
    supported()?;
    let binary = dir.join(WORKER.name);
    let model = dir.join(MODEL.name);
    WORKER
        .verify(&binary)
        .context("phone speech worker missing or invalid; run dcl phone setup")?;
    MODEL
        .verify(&model)
        .context("phone speech model missing or invalid; run dcl phone setup")?;
    let mut cmd = tokio::process::Command::new(binary);
    cmd.env_clear()
        .arg("worker")
        .arg(model)
        .args(["--device", "cpu", "--threads", "8"]);
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn never_run_unverified_worker() {
        let dir = tempfile::tempdir().unwrap();
        let error = command(dir.path()).err().unwrap().to_string();
        assert!(error.contains("phone speech worker"));
        assert!(error.contains("dcl phone setup") || error.contains("Linux x86-64"));
        File::create(dir.path().join("speech"))
            .unwrap()
            .set_len(WORKER.size)
            .unwrap();
        assert!(WORKER.verify(&dir.path().join("speech")).is_err());
        assert!(command(dir.path()).is_err());
    }
}
