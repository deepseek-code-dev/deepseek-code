use anyhow::{ensure, Context, Result};
use reqwest::blocking::Client;
use ring::digest;
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio_util::sync::CancellationToken;

const MODEL: &str = "Qwen3-TTS-12Hz-0.6B-CustomVoice";
const REVISION: &str = "70b274883e68023af521a9199603192d58ccdd3f";

// SHA-256 of the actual ModelScope files, not their Git LFS pointers.
const FILES: &[(&str, u64, &str)] = &[
    (
        "config.json",
        4908,
        "81aca2b6fac304944d8acf345272d8a9a727d5fc2e2e66b222ab4729340c7455",
    ),
    (
        "tokenizer_config.json",
        7344,
        "dc3c31c3bdaedd5016382bb3cbe07323026775ad51f5a4fb564505992ae4a670",
    ),
    (
        "merges.txt",
        1671839,
        "599bab54075088774b1733fde865d5bd747cbcc7a547c5bc12610e874e26f5e3",
    ),
    (
        "vocab.json",
        2776833,
        "ca10d7e9fb3ed18575dd1e277a2579c16d108e32f27439684afa0e10b1440910",
    ),
    (
        "model.safetensors",
        1811626576,
        "bc3c7e785eb961179c25450d1acff03f839e0002f2f3a5aeb67b5735c0fa2adb",
    ),
    (
        "speech_tokenizer/model.safetensors",
        682293092,
        "836b7b357f5ea43e889936a3709af68dfe3751881acefe4ecf0dbd30ba571258",
    ),
];

pub(super) fn prepare(cache: &Path, cancel: &CancellationToken) -> Result<PathBuf> {
    let dir = cache.join(MODEL);
    let url = format!("https://modelscope.cn/models/Qwen/{MODEL}/resolve/{REVISION}");
    let client = Client::builder()
        // ModelScope's LFS CDN rejects requests without a User-Agent.
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(3600))
        .build()?;
    for &(name, size, hash) in FILES {
        ensure_file(&dir.join(name), size, hash, cancel, || {
            client
                .get(format!("{url}/{name}"))
                .send()
                .and_then(|response| response.error_for_status())
                .map_err(|error| error.without_url().into())
        })
        .with_context(|| format!("preparing TTS model file {name}"))?;
    }
    Ok(dir)
}

fn ensure_file<R: Read>(
    path: &Path,
    size: u64,
    hash: &str,
    cancel: &CancellationToken,
    fetch: impl FnOnce() -> Result<R>,
) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "download cancelled");
    if path.metadata().is_ok_and(|m| m.len() == size)
        && copy_and_hash(File::open(path)?, std::io::sink(), cancel)? == hash
    {
        return Ok(());
    }
    let dir = path.parent().context("no model directory")?;
    fs::create_dir_all(dir)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    let downloaded = copy_and_hash(fetch()?.take(size + 1), &mut tmp, cancel)?;
    ensure!(downloaded == hash, "TTS file checksum mismatch");
    tmp.persist(path)?;
    Ok(())
}

fn copy_and_hash(
    mut input: impl Read,
    mut output: impl Write,
    cancel: &CancellationToken,
) -> Result<String> {
    let mut digest = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0; 128 * 1024];
    loop {
        ensure!(!cancel.is_cancelled(), "download cancelled");
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
        output.write_all(&buf[..n])?;
    }
    Ok(hex::encode(digest.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_download_is_not_published_and_verified_cache_is_reused() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("speech_tokenizer/model.safetensors");
        let hash = hex::encode(digest::digest(&digest::SHA256, b"valid"));
        let cancel = CancellationToken::new();
        let prepare = |bytes: &'static [u8]| ensure_file(&file, 5, &hash, &cancel, || Ok(bytes));
        assert!(prepare(b"bad").is_err());
        assert!(!file.exists());
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 0);
        prepare(b"valid").unwrap();
        prepare(b"must not fetch").unwrap();
        fs::write(&file, b"wrong").unwrap();
        prepare(b"valid").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"valid");
    }

    #[test]
    fn cancelling_a_download_discards_the_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("model.safetensors");
        let cancel = CancellationToken::new();
        let result = ensure_file(&file, 5, "", &cancel, || {
            cancel.cancel();
            Ok(&b"valid"[..])
        });
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
