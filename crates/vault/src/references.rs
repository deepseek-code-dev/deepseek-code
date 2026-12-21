use crate::{valid_name, Vault, Zeroizing};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};

const PREFIX: &str = "vault://";
const SEARCH_ESCAPE: &str = "vault-literal://";
const INVALID: &str = "Expected vault://name/field";
const MASK: &[u8] = b"[REDACTED]";
/// Fields that say who or where, not a secret. A short value such as `root`
/// would otherwise be masked wherever the word appears in the output.
const PLAIN_FIELDS: [&str; 6] = ["username", "user", "login", "email", "host", "port"];

fn parse_reference(rest: &str) -> Result<(&str, &str, &str)> {
    let (name, rest) = rest.split_once('/').context(INVALID)?;
    let end = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
        .count();
    let (field, after) = rest.split_at(end);
    ensure!(
        valid_name(name) && valid_name(field) && !after.starts_with('/'),
        INVALID
    );
    Ok((name, field, after))
}

/// One tool invocation. Readers share its masks, never a cache of authorizations.
#[derive(Clone)]
pub struct References {
    vault: Vault,
    masks: Arc<Mutex<Vec<Zeroizing<String>>>>,
}

impl References {
    pub fn new(vault: Vault) -> Self {
        Self {
            vault,
            masks: Default::default(),
        }
    }

    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    /// A fixed native operation needs one field, never interpolation or a mask cache.
    pub fn resolve_exact(&self, reference: &str) -> Result<Zeroizing<String>> {
        let (name, field) = reference
            .strip_prefix(PREFIX)
            .and_then(|s| s.split_once('/'))
            .context("Expected vault://name/field")?;
        self.vault.resolve_field(name, field)
    }

    fn protect(&self, value: String) -> Result<()> {
        let value = Zeroizing::new(value);
        let mut masks = self.masks.lock().unwrap();
        if !masks.contains(&value) {
            ensure!(
                masks.len() < 256,
                "Too many different Vault values in one call"
            );
            masks.push(value);
        }
        Ok(())
    }

    /// Scan only the supplied text. A field containing a reference is literal data.
    pub fn expand(&self, mut text: &str) -> Result<String> {
        let mut out = String::with_capacity(text.len());
        let mut count = 0;
        while let Some((before, rest)) = text.split_once(PREFIX) {
            count += 1;
            ensure!(count <= 64, "Too many Vault references in one value");
            let (name, field, after) = parse_reference(rest)?;
            let value = self.vault.resolve_field(name, field)?;
            if !PLAIN_FIELDS.contains(&field) {
                self.protect(value.to_string())?;
                let quoted = Zeroizing::new(serde_json::to_string(&*value)?);
                self.protect(quoted[1..quoted.len() - 1].to_owned())?;
            }
            out.push_str(before);
            out.push_str(&value);
            text = after;
        }
        out.push_str(text);
        Ok(out)
    }

    /// Only a bare scheme at a search boundary, never a partial name or field.
    pub fn search_prefix_only(text: &str) -> bool {
        text.match_indices(PREFIX).all(|(i, _)| {
            let rest = &text[i + PREFIX.len()..];
            rest.is_empty() || rest.starts_with(['|', ')', '$', '['])
        })
    }

    pub fn decode_search_literals(args: &mut [String]) {
        for arg in args {
            if arg.contains(SEARCH_ESCAPE) {
                *arg = arg.replace(SEARCH_ESCAPE, PREFIX);
            }
        }
    }

    /// Check syntax before asking for a foreground capability. Decode search
    /// literals only when the *entire* launch needs no expansion: a second scan
    /// could otherwise consume an escaped field as a live credential.
    pub fn needs_access(
        program: &Path,
        args: &mut [String],
        env: &[(String, String)],
    ) -> Result<bool> {
        let search = match program.file_stem().and_then(|s| s.to_str()) {
            Some("git") => args.first().is_some_and(|s| s == "grep"),
            Some("grep" | "rg") => true,
            _ => false,
        };
        let mut literal = false;
        let mut reference = false;
        for arg in args.iter() {
            if search && Self::search_prefix_only(arg) {
                literal |= arg.contains(PREFIX) || arg.contains(SEARCH_ESCAPE);
                continue;
            }
            for (i, _) in arg.match_indices(PREFIX) {
                parse_reference(&arg[i + PREFIX.len()..])?;
                reference = true;
            }
            literal |= search && arg.contains(SEARCH_ESCAPE);
        }
        for (key, value) in env {
            if !key.starts_with("BASH_FUNC_") {
                for (i, _) in value.match_indices(PREFIX) {
                    parse_reference(&value[i + PREFIX.len()..])?;
                    reference = true;
                }
            }
        }
        if literal {
            ensure!(
                !reference,
                "Cannot mix Vault search literals and credential references"
            );
            Self::decode_search_literals(args);
        }
        Ok(reference)
    }

    /// Operate on the final argument vector, never program names, shell source or keys.
    pub fn prepare(
        &self,
        program: &Path,
        args: &mut Vec<String>,
        env: &mut [(String, String)],
    ) -> Result<()> {
        ensure!(
            !program.to_string_lossy().contains(PREFIX),
            "Invalid Vault executable"
        );
        let stem = program
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        let dsb = stem == "dsb";
        let mut sensitive = false;
        for i in 0..args.len() {
            if !args[i].contains(PREFIX) {
                continue;
            }
            let prev = i.checked_sub(1).map(|j| args[j].as_str());
            // A nested shell would parse the interpolated value as code again.
            if matches!(
                stem.as_str(),
                "sh" | "bash"
                    | "dash"
                    | "zsh"
                    | "ksh"
                    | "fish"
                    | "brush"
                    | "cmd"
                    | "powershell"
                    | "pwsh"
            ) {
                ensure!(
                    !prev.is_some_and(|s| (s.starts_with('-') && s.ends_with('c'))
                        || s.eq_ignore_ascii_case("-command")
                        || s.eq_ignore_ascii_case("/c")),
                    "Pass Vault references as data or environment variables, not shell code"
                );
            }
            if dsb {
                ensure!(
                    prev == Some("--arg")
                        && args[i]
                            .split_once('=')
                            .is_some_and(|(key, _)| !key.is_empty() && !key.contains(PREFIX)),
                    "Use dsb --arg key=vault://name/field, not script source"
                );
                sensitive = true;
            }
            let value = self.expand(&args[i])?;
            if matches!(prev, Some("-u" | "--user")) {
                self.protect(STANDARD.encode(&value))?;
            }
            args[i] = value;
        }
        for (key, value) in env {
            if value.contains(PREFIX) && !key.starts_with("BASH_FUNC_") {
                *value = self.expand(value)?;
                sensitive = true;
            }
        }
        if dsb && sensitive {
            for flag in ["--no-record", "--sensitive"] {
                if !args.iter().any(|s| s == flag) {
                    args.insert(0, flag.into());
                }
            }
        }
        Ok(())
    }

    pub fn redact(&self, text: &str) -> String {
        let mut output = Vec::new();
        self.mask(text.as_bytes(), true, &mut output);
        String::from_utf8_lossy(&output).into_owned()
    }

    /// Use separate pending buffers per pipe. An empty final chunk signals EOF.
    pub fn mask_chunk(&self, pending: &mut Vec<u8>, chunk: &[u8], out: &mut Vec<u8>) {
        pending.extend_from_slice(chunk);
        out.clear();
        let used = self.mask(pending, chunk.is_empty(), out);
        pending.drain(..used);
    }

    // Never flush a suffix that could complete a match in the next pipe read.
    fn mask(&self, bytes: &[u8], eof: bool, out: &mut Vec<u8>) -> usize {
        let masks = self.masks.lock().unwrap();
        if masks.is_empty() {
            out.extend_from_slice(bytes);
            return bytes.len();
        }
        let mut pos = 0;
        while pos < bytes.len() {
            let rest = &bytes[pos..];
            let mut longest = 0;
            for mask in masks.iter() {
                let value = mask.as_bytes();
                if !eof && rest.len() < value.len() && value.starts_with(rest) {
                    return pos;
                }
                if rest.starts_with(value) {
                    longest = longest.max(value.len());
                }
            }
            if longest == 0 {
                out.push(bytes[pos]);
                pos += 1;
            } else {
                out.extend_from_slice(MASK);
                pos += longest;
            }
        }
        pos
    }

    pub fn filter<R: Read>(&self, reader: R) -> impl Read + use<R> {
        Filter {
            reader,
            refs: self.clone(),
            pending: Zeroizing::default(),
            ready: Vec::new(),
            offset: 0,
        }
    }
}

struct Filter<R> {
    reader: R,
    refs: References,
    pending: Zeroizing<Vec<u8>>,
    ready: Vec<u8>,
    offset: usize,
}

impl<R: Read> Read for Filter<R> {
    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        if dest.is_empty() {
            return Ok(0);
        }
        while self.offset == self.ready.len() {
            let mut buf = [0; 8192];
            let n = self.reader.read(&mut buf)?;
            self.refs
                .mask_chunk(&mut self.pending, &buf[..n], &mut self.ready);
            self.offset = 0;
            if n == 0 {
                break;
            }
        }
        let n = (&self.ready[self.offset..]).read(dest)?;
        self.offset += n;
        Ok(n)
    }
}
