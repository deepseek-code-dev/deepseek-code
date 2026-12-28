//! What the host, never a script, allows beyond the defaults: which files a
//! page may receive, the upload staging area, and which extension pages may
//! be opened.

use crate::page::bounded;
use crate::OpError;
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};

/// At most this many files go into one file input.
pub const MAX_UPLOAD_FILES: usize = 32;
/// The largest single file for a page. Bigger files are refused before
/// anything is sent, for the in-page route as for CDP.
pub const MAX_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;

/// What the host allows beyond the defaults.
#[derive(Clone, Debug, Default)]
pub struct Grants {
    /// When set, uploads come only from this folder (and the staging area).
    pub upload_dir: Option<PathBuf>,
    /// Files staged with `browser-use upload`; a relative name is looked up
    /// here first.
    pub staging_dir: Option<PathBuf>,
    /// Folders that are never uploaded (for example browser profiles this
    /// host keeps), besides the built-in list of sensitive places.
    pub protected: Vec<PathBuf>,
    /// The host turned uploads off.
    pub uploads_off: bool,
    /// The browser reads this machine's disk (it was started here), so a
    /// file input can take the path itself. Otherwise the file's bytes are
    /// put into the page.
    pub files_local: bool,
    /// IDs of extensions whose `chrome-extension://` pages may be opened.
    pub extensions: Vec<String>,
    /// Scripts may intercept requests (page.route).
    pub routes: bool,
    /// Scripts may read and change cookies.
    pub cookies: bool,
    /// Downloads are saved here; without it they are refused.
    pub download_dir: Option<PathBuf>,
}

/// Whether `id` looks like a Chrome extension ID (32 letters a-p).
pub fn is_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

fn not_sent(reason: &'static str, message: String) -> OpError {
    OpError::NotSent { reason, message }
}

/// Folder names whose contents are credentials or private browser data.
const SENSITIVE_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".gpg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".password-store",
    ".pki",
    ".gcloud",
    "gcloud",
    "keyrings",
    ".terraform.d",
    ".vault",
    ".mozilla",
    ".thunderbird",
    "google-chrome",
    "google-chrome-beta",
    "google-chrome-unstable",
    "chromium",
    "bravesoftware",
    "microsoft-edge",
    "microsoft edge",
    "user data",
    "firefox",
    "keychains",
    "1password",
    "bitwarden",
    ".electrum",
    ".bitcoin",
    ".ethereum",
];

/// File names (lower case) that hold credentials.
const SENSITIVE_NAMES: &[&str] = &[
    ".netrc",
    "_netrc",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".pgpass",
    ".my.cnf",
    ".htpasswd",
    ".boto",
    ".s3cfg",
    "credentials",
    "credentials.json",
    "credentials.db",
    "access_tokens.db",
    "login data",
    "login data for account",
    "cookies",
    "web data",
    "local state",
    "logins.json",
    "key3.db",
    "key4.db",
    "cookies.sqlite",
    "wallet.dat",
    "shadow",
    "gshadow",
    "sudoers",
    "master.key",
    "token.json",
    ".vault-token",
];

/// File extensions (lower case, without the dot) of keys and key stores.
const SENSITIVE_EXTENSIONS: &[&str] = &[
    "pem", "key", "p12", "pfx", "jks", "keystore", "kdbx", "kdb", "ppk", "asc", "gpg", "pgp",
    "ovpn",
];

/// Why `path` (canonical) must not leave this machine, if it must not.
pub fn sensitive(path: &Path, protected: &[PathBuf]) -> Option<&'static str> {
    if protected.iter().any(|p| path.starts_with(p)) {
        return Some("a browser profile or other data this host protects");
    }
    #[cfg(unix)]
    for system in ["/proc", "/sys", "/dev", "/run", "/var/run"] {
        if path.starts_with(system) {
            return Some("a system location");
        }
    }
    let dirs = path.parent().into_iter().flat_map(|p| p.components());
    for part in dirs {
        if let Component::Normal(name) = part {
            let name = name.to_string_lossy().to_lowercase();
            if SENSITIVE_DIRS.contains(&name.as_str()) {
                return Some("a folder of keys, credentials or browser data");
            }
        }
    }
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    if SENSITIVE_NAMES.contains(&name.as_str()) {
        return Some("a credentials file");
    }
    if name == ".env"
        || (name.starts_with(".env.") && !name.ends_with(".example") && !name.ends_with(".sample"))
    {
        return Some("an environment file with secrets");
    }
    if name.ends_with("_history") || name == ".history" {
        return Some("a shell history");
    }
    let key_name = name.trim_end_matches(".pub");
    if !name.ends_with(".pub")
        && [
            "id_rsa",
            "id_dsa",
            "id_ecdsa",
            "id_ed25519",
            "id_ecdsa_sk",
            "id_ed25519_sk",
        ]
        .iter()
        .any(|k| key_name == *k || key_name.starts_with(&format!("{k}-")))
    {
        return Some("a private SSH key");
    }
    if let Some((_, extension)) = name.rsplit_once('.') {
        if SENSITIVE_EXTENSIONS.contains(&extension) {
            return Some("a key or key store");
        }
    }
    None
}

/// One file ready for a page.
#[derive(Clone, Debug, PartialEq)]
pub struct UploadFile {
    pub path: PathBuf,
    pub name: String,
    pub bytes: u64,
}

impl Grants {
    /// The files a script named, resolved and checked. A relative name is
    /// taken from the staging area if it is there, else from the upload
    /// folder, else from the current directory. Sensitive files are refused
    /// wherever they are; with an upload folder, nothing outside it (or the
    /// staging area) is allowed.
    pub fn upload_files(&self, wanted: &Value) -> Result<Vec<UploadFile>, OpError> {
        if self.uploads_off {
            return Err(not_sent(
                "uploads_off",
                "file uploads are off for this browser".into(),
            ));
        }
        let names: Vec<&str> = match wanted {
            Value::String(name) => vec![name.as_str()],
            Value::Array(list) => list
                .iter()
                .map(|v| v.as_str())
                .collect::<Option<_>>()
                .ok_or_else(|| {
                    not_sent(
                        "invalid_argument",
                        "setInputFiles takes file names (strings)".into(),
                    )
                })?,
            _ => {
                return Err(not_sent(
                    "invalid_argument",
                    "setInputFiles takes a file name or a list of them".into(),
                ))
            }
        };
        if names.len() > MAX_UPLOAD_FILES {
            return Err(not_sent(
                "invalid_argument",
                format!("at most {MAX_UPLOAD_FILES} files"),
            ));
        }
        let real = |dir: &PathBuf| dir.canonicalize().ok();
        let staging = self.staging_dir.as_ref().and_then(real);
        let root = match &self.upload_dir {
            Some(dir) => Some(real(dir).ok_or_else(|| {
                not_sent(
                    "uploads_off",
                    "the upload folder the host named is missing".into(),
                )
            })?),
            None => None,
        };
        let protected: Vec<PathBuf> = self
            .protected
            .iter()
            .filter_map(|p| p.canonicalize().ok())
            .collect();
        names
            .into_iter()
            .map(|name| {
                let shown = bounded(name, 120);
                if name.is_empty() {
                    return Err(not_sent("invalid_argument", "an empty file name".into()));
                }
                let path = Path::new(name);
                let joined = if path.is_absolute() {
                    path.to_owned()
                } else {
                    let staged = staging
                        .as_ref()
                        .map(|s| s.join(path))
                        .filter(|p| p.exists());
                    match (staged, &root) {
                        (Some(staged), _) => staged,
                        (None, Some(root)) => root.join(path),
                        (None, None) => std::env::current_dir()
                            .map_err(|_| not_sent("file_not_found", "no current directory".into()))?
                            .join(path),
                    }
                };
                let real = joined
                    .canonicalize()
                    .map_err(|_| not_sent("file_not_found", format!("{shown:?} does not exist")))?;
                let in_staging = staging.as_ref().is_some_and(|s| real.starts_with(s));
                if let Some(root) = &root {
                    if !real.starts_with(root) && !in_staging {
                        return Err(not_sent(
                            "outside_upload_dir",
                            format!("{shown:?} is outside the upload folder the host allowed"),
                        ));
                    }
                }
                if let Some(why) = sensitive(&real, &protected) {
                    return Err(not_sent(
                        "sensitive_file",
                        format!("{shown:?} is {why}; it is never uploaded"),
                    ));
                }
                let meta = std::fs::metadata(&real)
                    .map_err(|_| not_sent("file_not_found", format!("{shown:?} cannot be read")))?;
                if !meta.is_file() {
                    return Err(not_sent(
                        "file_not_found",
                        format!("{shown:?} is not a file"),
                    ));
                }
                if meta.len() > MAX_UPLOAD_BYTES {
                    return Err(not_sent(
                        "file_too_large",
                        format!(
                            "{shown:?} is larger than {} MB",
                            MAX_UPLOAD_BYTES / 1024 / 1024
                        ),
                    ));
                }
                let name = real
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(UploadFile {
                    path: real,
                    name,
                    bytes: meta.len(),
                })
            })
            .collect()
    }
}

/// A file name safe to keep in the staging area: its base name, without
/// path separators, control or reserved characters.
pub fn clean_name(name: &str) -> Option<String> {
    let base = name.trim().replace('\\', "/");
    let base = base.rsplit('/').next().unwrap_or_default();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"|?*".contains(*c))
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_owned();
    let cleaned: String = cleaned.chars().take(120).collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// The staging area: what `browser-use upload` (and `serve`'s upload
/// request) keep for later `setInputFiles` calls.
pub struct Staging {
    pub dir: PathBuf,
}

impl Staging {
    fn ensure(&self) -> anyhow::Result<PathBuf> {
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(self.dir.canonicalize()?)
    }

    /// Stores `data` as `name` (replacing a file of that name) and returns
    /// its receipt: absolute path, the name to pass to setInputFiles, size
    /// and SHA-256.
    pub fn save(&self, name: &str, data: &[u8]) -> anyhow::Result<Value> {
        use sha2::Digest;
        let name = clean_name(name).ok_or_else(|| anyhow::anyhow!("the file needs a name"))?;
        anyhow::ensure!(
            data.len() as u64 <= MAX_UPLOAD_BYTES,
            "the file is larger than {} MB",
            MAX_UPLOAD_BYTES / 1024 / 1024
        );
        let dir = self.ensure()?;
        let path = dir.join(&name);
        let temp = dir.join(format!(".{name}.part"));
        std::fs::write(&temp, data)?;
        std::fs::rename(&temp, &path)?;
        let sha = sha2::Sha256::digest(data);
        let sha: String = sha.iter().map(|b| format!("{b:02x}")).collect();
        Ok(json!({"path": path, "relativePath": name, "bytes": data.len(), "sha256": sha}))
    }

    /// Copies a local file into the staging area, refusing sensitive files.
    pub fn copy_in(
        &self,
        source: &Path,
        name: Option<&str>,
        protected: &[PathBuf],
    ) -> anyhow::Result<Value> {
        let real = source
            .canonicalize()
            .map_err(|_| anyhow::anyhow!("{} does not exist", source.display()))?;
        if let Some(why) = sensitive(&real, protected) {
            anyhow::bail!("{} is {why}; it is never uploaded", source.display());
        }
        let meta = std::fs::metadata(&real)?;
        anyhow::ensure!(meta.is_file(), "{} is not a file", source.display());
        anyhow::ensure!(
            meta.len() <= MAX_UPLOAD_BYTES,
            "{} is larger than {} MB",
            source.display(),
            MAX_UPLOAD_BYTES / 1024 / 1024
        );
        let data = std::fs::read(&real)?;
        let fallback = real
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.save(name.unwrap_or(&fallback), &data)
    }

    pub fn list(&self) -> anyhow::Result<Value> {
        let mut files = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() {
                        files.push(json!({"relativePath": name, "bytes": meta.len(), "path": entry.path()}));
                    }
                }
            }
        }
        files.sort_by(|a, b| a["relativePath"].as_str().cmp(&b["relativePath"].as_str()));
        Ok(Value::Array(files))
    }

    pub fn delete(&self, name: &str) -> anyhow::Result<bool> {
        let name = clean_name(name).ok_or_else(|| anyhow::anyhow!("which file?"))?;
        let path = self.dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reason(result: Result<Vec<UploadFile>, OpError>) -> &'static str {
        result.unwrap_err().reason()
    }

    #[test]
    fn uploads_take_any_file_but_sensitive_ones() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().canonicalize().unwrap();
        std::fs::write(real.join("a.txt"), "a").unwrap();
        std::fs::create_dir(real.join(".ssh")).unwrap();
        std::fs::write(real.join(".ssh/config"), "x").unwrap();
        for name in ["id_ed25519", "server.pem", ".env", "Login Data", ".netrc"] {
            std::fs::write(real.join(name), "x").unwrap();
        }
        std::fs::write(real.join("id_ed25519.pub"), "x").unwrap();
        std::fs::write(real.join(".env.example"), "x").unwrap();
        let grants = Grants::default();
        let a = real.join("a.txt");
        assert_eq!(
            grants.upload_files(&json!(a.to_str().unwrap())).unwrap(),
            vec![UploadFile {
                path: a.clone(),
                name: "a.txt".into(),
                bytes: 1
            }]
        );
        for name in [
            ".ssh/config",
            "id_ed25519",
            "server.pem",
            ".env",
            "Login Data",
            ".netrc",
        ] {
            let path = real.join(name);
            assert_eq!(
                reason(grants.upload_files(&json!(path.to_str().unwrap()))),
                "sensitive_file",
                "{name}"
            );
        }
        for name in ["id_ed25519.pub", ".env.example"] {
            let path = real.join(name);
            assert!(
                grants.upload_files(&json!(path.to_str().unwrap())).is_ok(),
                "{name}"
            );
        }
        let protected = Grants {
            protected: vec![real.clone()],
            ..Grants::default()
        };
        assert_eq!(
            reason(protected.upload_files(&json!(a.to_str().unwrap()))),
            "sensitive_file"
        );
        let off = Grants {
            uploads_off: true,
            ..Grants::default()
        };
        assert_eq!(
            reason(off.upload_files(&json!(a.to_str().unwrap()))),
            "uploads_off"
        );
    }

    #[test]
    fn an_upload_folder_and_the_staging_area_limit_where_files_come_from() {
        let root = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "a").unwrap();
        std::fs::write(outside.path().join("s.txt"), "s").unwrap();
        let store = Staging {
            dir: staging.path().to_owned(),
        };
        let receipt = store.save("../b.txt", b"bb").unwrap();
        assert_eq!(receipt["relativePath"], "b.txt");
        assert_eq!(receipt["bytes"], 2);
        let grants = Grants {
            upload_dir: Some(root.path().to_owned()),
            staging_dir: Some(staging.path().to_owned()),
            ..Grants::default()
        };
        let files = grants.upload_files(&json!(["a.txt", "b.txt"])).unwrap();
        assert_eq!(
            files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["a.txt", "b.txt"]
        );
        let escape = format!(
            "../{}/s.txt",
            outside.path().file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(
            reason(grants.upload_files(&json!(escape))),
            "outside_upload_dir"
        );
        let other = outside.path().join("s.txt");
        assert_eq!(
            reason(grants.upload_files(&json!(other.to_str().unwrap()))),
            "outside_upload_dir"
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&other, root.path().join("link.txt")).unwrap();
            assert_eq!(
                reason(grants.upload_files(&json!("link.txt"))),
                "outside_upload_dir"
            );
        }
        assert_eq!(
            reason(grants.upload_files(&json!("missing.txt"))),
            "file_not_found"
        );
        assert_eq!(reason(grants.upload_files(&json!([1]))), "invalid_argument");
        let many: Vec<&str> = vec!["a.txt"; MAX_UPLOAD_FILES + 1];
        assert_eq!(
            reason(grants.upload_files(&json!(many))),
            "invalid_argument"
        );
        assert_eq!(store.list().unwrap().as_array().unwrap().len(), 1);
        assert!(store.delete("b.txt").unwrap());
        assert!(!store.delete("b.txt").unwrap());
    }

    #[test]
    fn extension_ids_are_32_letters_a_to_p() {
        assert!(is_extension_id("nidmcfeadaipnblkkddjmlnjjmhffkea"));
        assert!(!is_extension_id("nidmcfeadaipnblkkddjmlnjjmhffkez"));
        assert!(!is_extension_id("abc"));
    }
}
