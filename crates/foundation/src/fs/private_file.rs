use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

/// Opens a file for appending. A new file is readable only by its owner.
pub fn private_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}
