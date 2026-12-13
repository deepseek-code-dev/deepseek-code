//! Publish a fresh inode, never overwrite the running image or the Cargo binary.
use std::path::{Path, PathBuf};

pub fn install(root: &Path) -> PathBuf {
    let exe = root.join("dcl");
    let next = root.join("dcl.new");
    crate::test_executable::copy(env!("CARGO_BIN_EXE_dcl"), &next).unwrap();
    std::fs::rename(next, &exe).unwrap();
    exe
}

pub fn inode(path: impl AsRef<Path>) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).unwrap().ino()
}
