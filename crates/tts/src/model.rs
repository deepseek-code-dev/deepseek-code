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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Source {
    ModelScope,
    HuggingFace,
}

impl Source {
    fn url(self, name: &str) -> String {
        let (base, revision) = match self {
            Self::ModelScope => (
                "https://modelscope.cn/models",
                "70b274883e68023af521a9199603192d58ccdd3f",
            ),
            Self::HuggingFace => (
                "https://huggingface.co",
                "85e237c12c027371202489a0ec509ded67b5e4b5",
            ),
        };
        format!("{base}/Qwen/{MODEL}/resolve/{revision}/{name}")
    }
}

fn source_order(setting: &str, zone: &str) -> Result<Vec<Source>> {
    use Source::{HuggingFace, ModelScope};

    match setting.trim().to_ascii_lowercase().as_str() {
        "modelscope" => return Ok(vec![ModelScope]),
        "huggingface" => return Ok(vec![HuggingFace]),
        "" | "auto" => (),
        _ => anyhow::bail!("DEEPSEEK_CODE_TTS_SOURCE must be auto, modelscope or huggingface"),
    }

    // Avoid an IP lookup. A UTC offset alone would also match e.g. Singapore.
    match zone.trim().trim_start_matches(':') {
        "Asia/Shanghai" | "Asia/Urumqi" | "Asia/Chongqing" | "Asia/Chungking" | "Asia/Harbin"
        | "Asia/Kashgar" | "PRC" => Ok(vec![ModelScope, HuggingFace]),
        _ => Ok(vec![HuggingFace, ModelScope]),
    }
}

// Both pinned revisions share these file sizes and SHA-256s (not LFS pointer hashes).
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
    let zone = std::env::var("TZ")
        .or_else(|_| iana_time_zone::get_timezone())
        .unwrap_or_default();
    let setting = std::env::var("DEEPSEEK_CODE_TTS_SOURCE").unwrap_or_default();
    let mut sources = source_order(&setting, &zone)?;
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
        let fetch = |source: Source| {
            client
                .get(source.url(name))
                .send()
                .and_then(|response| response.error_for_status())
                .map_err(|error| error.without_url().into())
        };
        ensure_file(&dir.join(name), size, hash, cancel, &mut sources, fetch)
            .with_context(|| format!("preparing TTS model file {name}"))?;
    }
    Ok(dir)
}

fn ensure_file<R: Read>(
    path: &Path,
    size: u64,
    hash: &str,
    cancel: &CancellationToken,
    sources: &mut [Source],
    mut fetch: impl FnMut(Source) -> Result<R>,
) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "download cancelled");
    if path.metadata().is_ok_and(|m| m.len() == size)
        && copy_and_hash(File::open(path)?, std::io::sink(), cancel)? == hash
    {
        return Ok(());
    }
    let dir = path.parent().context("no model directory")?;
    fs::create_dir_all(dir)?;
    let mut failures = Vec::new();
    for i in 0..sources.len() {
        ensure!(!cancel.is_cancelled(), "download cancelled");
        let mut tmp = NamedTempFile::new_in(dir)?;
        let source = sources[i];
        let result = fetch(source).and_then(|response| {
            let downloaded = copy_and_hash(response.take(size + 1), &mut tmp, cancel)?;
            ensure!(downloaded == hash, "TTS file checksum mismatch");
            Ok(())
        });
        ensure!(!cancel.is_cancelled(), "download cancelled");
        if let Err(error) = result {
            if error.is::<CacheWrite>() {
                return Err(error);
            }
            failures.push(format!("{source:?}: {error:#}"));
            continue;
        }
        tmp.persist(path)?;
        // Don't repeat a failed connection for each remaining file.
        sources.swap(0, i);
        return Ok(());
    }
    anyhow::bail!("TTS download failed: {}", failures.join("; "))
}

#[derive(Debug)]
struct CacheWrite;

impl std::fmt::Display for CacheWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("writing TTS model cache")
    }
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
        output.write_all(&buf[..n]).context(CacheWrite)?;
    }
    Ok(hex::encode(digest.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Source::{HuggingFace, ModelScope};

    #[test]
    fn auto_prefers_modelscope_only_for_mainland_time_zones() {
        for zone in ["Asia/Shanghai", "Asia/Urumqi", ":Asia/Chongqing", "PRC"] {
            assert_eq!(
                source_order("auto", zone).unwrap(),
                [ModelScope, HuggingFace]
            );
        }
        for zone in [
            "Asia/Hong_Kong",
            "Asia/Macau",
            "Asia/Taipei",
            "Asia/Singapore",
            "America/New_York",
            "UTC",
            "",
        ] {
            assert_eq!(source_order("", zone).unwrap(), [HuggingFace, ModelScope]);
        }
    }

    #[test]
    fn explicit_source_disables_fallback_and_uses_its_own_revision() {
        let ms = source_order("ModelScope", "UTC").unwrap();
        let hf = source_order("huggingface", "Asia/Shanghai").unwrap();
        assert_eq!(ms, [ModelScope]);
        assert_eq!(hf, [HuggingFace]);
        assert!(source_order("unknown", "UTC").is_err());
        let file = "speech_tokenizer/model.safetensors";
        assert_eq!(
            ms[0].url(file),
            format!("https://modelscope.cn/models/Qwen/{MODEL}/resolve/70b274883e68023af521a9199603192d58ccdd3f/{file}")
        );
        assert_eq!(
            hf[0].url(file),
            format!("https://huggingface.co/Qwen/{MODEL}/resolve/85e237c12c027371202489a0ec509ded67b5e4b5/{file}")
        );
    }

    #[test]
    fn fallback_retries_the_file_and_keeps_the_working_source_first() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("config.json");
        let hash = hex::encode(digest::digest(&digest::SHA256, b"valid"));
        let cancel = CancellationToken::new();
        let mut sources = source_order("auto", "UTC").unwrap();
        let mut attempts = Vec::new();
        ensure_file(&file, 5, &hash, &cancel, &mut sources, |source| {
            attempts.push(source);
            match source {
                HuggingFace => anyhow::bail!("unreachable"),
                ModelScope => Ok(&b"valid"[..]),
            }
        })
        .unwrap();
        assert_eq!(attempts, [HuggingFace, ModelScope]);
        assert_eq!(sources, [ModelScope, HuggingFace]);
        assert_eq!(fs::read(file).unwrap(), b"valid");
    }

    #[test]
    fn failed_download_is_not_published_and_verified_cache_is_reused() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("speech_tokenizer/model.safetensors");
        let hash = hex::encode(digest::digest(&digest::SHA256, b"valid"));
        let cancel = CancellationToken::new();
        let prepare = |bytes: &'static [u8]| {
            let mut sources = [ModelScope, HuggingFace];
            ensure_file(&file, 5, &hash, &cancel, &mut sources, |_| Ok(bytes))
        };
        let error = prepare(b"bad").unwrap_err().to_string();
        assert!(error.contains("ModelScope: TTS file checksum mismatch"));
        assert!(error.contains("HuggingFace: TTS file checksum mismatch"));
        assert!(!file.exists());
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 0);
        prepare(b"valid").unwrap();
        let no_fetch = |_| -> Result<&[u8]> { panic!("must reuse the verified ModelScope cache") };
        ensure_file(&file, 5, &hash, &cancel, &mut [HuggingFace], no_fetch).unwrap();
        fs::write(&file, b"wrong").unwrap();
        prepare(b"valid").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"valid");
    }

    #[test]
    fn cancelling_a_download_discards_the_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("model.safetensors");
        let cancel = CancellationToken::new();
        let mut sources = [ModelScope, HuggingFace];
        let result = ensure_file(&file, 5, "", &cancel, &mut sources, |source| {
            assert_eq!(source, ModelScope, "cancellation must not switch sources");
            cancel.cancel();
            Ok(&b"valid"[..])
        });
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
