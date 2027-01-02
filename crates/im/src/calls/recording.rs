use crate::ImResult;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

fn private_dir(path: &Path, existing: bool) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if let Err(err) = builder.create(path) {
        if !existing
            || err.kind() != io::ErrorKind::AlreadyExists
            || !path.symlink_metadata()?.is_dir()
        {
            return Err(err);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        // The directory is empty when first protected. Never create data if
        // the filesystem cannot enforce a private inheritable DACL.
        let system = PathBuf::from(std::env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?)
            .join("System32");
        let who = Command::new(system.join("whoami.exe"))
            .args(["/user", "/fo", "csv", "/nh"])
            .creation_flags(0x08000000)
            .output()?;
        let csv = String::from_utf8_lossy(&who.stdout);
        let sid = csv
            .rsplit(',')
            .next()
            .unwrap_or_default()
            .trim()
            .trim_matches('"');
        if !who.status.success()
            || !sid.starts_with("S-1-")
            || !sid[2..].bytes().all(|b| b.is_ascii_digit() || b == b'-')
            || !Command::new(system.join("icacls.exe"))
                .arg(path)
                .args(["/inheritance:r", "/grant:r", &format!("*{sid}:(OI)(CI)F")])
                .creation_flags(0x08000000)
                .output()?
                .status
                .success()
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

fn create(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.write(true).create_new(true).open(path)
}

/// Ten seconds of audio: the most a power cut can take from a recording.
const SAVE_EVERY: u32 = 320_000;

struct Wave {
    file: File,
    bytes: u32,
    saved: u32,
}

impl Wave {
    fn header(&mut self) -> io::Result<()> {
        let mut h =
            *b"RIFF....WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data....";
        h[4..8].copy_from_slice(&(self.bytes + 36).to_le_bytes());
        h[40..].copy_from_slice(&self.bytes.to_le_bytes());
        self.file.rewind()?;
        self.file.write_all(&h)?;
        self.saved = self.bytes;
        self.file.seek(io::SeekFrom::End(0)).map(|_| ())
    }
}

impl Drop for Wave {
    fn drop(&mut self) {
        let _ = self.header();
    }
}

pub struct Recording {
    dir: PathBuf,
    waves: HashMap<String, Wave>,
    log: File,
    remaining: u64,
}

impl Recording {
    pub fn open(root: &Path, limit: u64) -> ImResult<Self> {
        private_dir(root, true)?;
        let dir = root.join(Uuid::new_v4().to_string());
        private_dir(&dir, false)?;
        let log = create(&dir.join("transcript.jsonl"))?;
        let mut out = Self {
            dir,
            waves: HashMap::new(),
            log,
            remaining: limit.saturating_sub(256),
        };
        out.line(json!({"started_utc":chrono::Utc::now()}))?;
        Ok(out)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn reserve(&mut self, bytes: u64) -> ImResult<()> {
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or(io::Error::from(io::ErrorKind::StorageFull))?;
        Ok(())
    }

    pub fn line(&mut self, value: Value) -> ImResult<()> {
        let line = format!("{value}\n");
        self.reserve(line.len() as u64)?;
        self.log.write_all(line.as_bytes())?;
        Ok(())
    }

    pub fn segment(
        &mut self,
        track: &str,
        epoch: u64,
        speaker: &str,
        segment: &super::Segment,
    ) -> ImResult<()> {
        self.line(json!({"track":track,"speaker":speaker,"epoch":epoch,"segment":segment}))
    }

    pub fn audio(&mut self, key: &str, at_ms: u64, pcm: &[i16]) -> ImResult<()> {
        if !self.waves.contains_key(key) {
            self.reserve(44)?;
            let name = format!("track-{}.wav", self.waves.len() + 1);
            let mut wave = Wave {
                file: create(&self.dir.join(&name))?,
                bytes: 0,
                saved: 0,
            };
            wave.header()?;
            self.line(json!({"track": name, "participant":key, "start_ms":at_ms}))?;
            self.waves.insert(key.into(), wave);
        }
        self.reserve(pcm.len() as u64 * 2)?;
        let wave = self.waves.get_mut(key).unwrap();
        let data: Vec<_> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        if u64::from(wave.bytes) + data.len() as u64 + 36 > u32::MAX as u64 {
            return Err(io::Error::from(io::ErrorKind::StorageFull).into());
        }
        wave.file.write_all(&data)?;
        wave.bytes += data.len() as u32;
        if wave.bytes - wave.saved >= SAVE_EVERY {
            wave.header()?;
            wave.file.sync_data()?;
            self.log.sync_data()?;
        }
        Ok(())
    }

    /// A queued recorder can checkpoint earlier to leave room for in-flight audio.
    pub fn checkpoint(&mut self) -> ImResult<()> {
        for wave in self.waves.values_mut() {
            wave.header()?;
            wave.file.sync_data()?;
        }
        self.log.sync_data()?;
        Ok(())
    }

    pub fn close_audio(&mut self) -> ImResult<()> {
        for (_, mut wave) in self.waves.drain() {
            wave.header()?;
        }
        Ok(())
    }

    pub fn close(mut self, reason: &str) -> ImResult<()> {
        self.remaining += 256;
        self.line(json!({"ended_utc":chrono::Utc::now(),"reason":reason}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_cut_off_by_a_crash_is_still_playable() {
        let root = tempfile::tempdir().unwrap();
        let mut rec = Recording::open(&root.path().join("calls"), 10_000_000).unwrap();
        let pcm = vec![7i16; 16_000];
        for second in 0..25 {
            rec.audio("a", second * 1000, &pcm).unwrap();
        }
        let bytes = fs::read(rec.dir.join("track-1.wav")).unwrap();
        // No destructor runs in a crash.
        std::mem::forget(rec);
        let size = u32::from_le_bytes(bytes[40..44].try_into().unwrap());
        assert_eq!(size, 640_000);
        assert_eq!(bytes.len(), 44 + 25 * 32_000);
        assert!(bytes[44..].chunks(2).all(|s| s == [7, 0]));
    }
}
