//! A stand-in for the ssh client: the "host" is another home directory on this
//! computer.
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// Refuses to connect while `$FAKE_HOME/down` exists.
pub(crate) const SSH: &str = r#"#!/bin/sh
# Options up to the host, then `-- command`.
for word; do case $word in
  -G) echo "hostname box"; echo "userknownhostsfile $FAKE_KNOWN"; exit 0;;
  check|exit|ControlMaster=yes) exit 0;;
esac; done
while [ "$1" != -- ]; do shift; done
[ ! -e "$FAKE_HOME/down" ] || exit 255
echo connection >>"$FAKE_HOME/connections"
HOME=$FAKE_HOME ON_HOST=yes SHELL=/bin/sh exec sh -c "$2"
"#;

/// The agent outlives its connection on purpose, so the test has to end it.
pub(crate) struct Agents(pub(crate) PathBuf);
impl Drop for Agents {
    fn drop(&mut self) {
        let home = format!("HOME={}", self.0.display());
        for process in fs::read_dir("/proc").unwrap().flatten() {
            let read = |name| fs::read(process.path().join(name)).unwrap_or_default();
            let serves = read("cmdline").split(|b| *b == 0).any(|word| word == b"--serve");
            if serves && read("environ").split(|b| *b == 0).any(|word| word == home.as_bytes()) {
                let _ = std::process::Command::new("kill").arg(process.file_name()).status();
            }
        }
    }
}

pub(crate) fn program(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
