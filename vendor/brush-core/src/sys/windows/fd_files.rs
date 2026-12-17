//! Files standing in for descriptors, which programs on Windows can't inherit.

use std::{
    io,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::{
    ShellFd,
    openfiles::{OpenFile, OpenFiles},
    processes::LaunchRequest,
};

/// Files that are deleted when this is dropped.
#[derive(Default)]
pub(crate) struct TemporaryFiles(Vec<PathBuf>);

impl Drop for TemporaryFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Gives a program a file with the output of each `<(...)` among its arguments, in place
/// of its `/dev/fd` path, so the program starts when the output is complete. Other
/// descriptors beyond the standard streams stay with the shell.
///
/// # Arguments
///
/// * `request` - The program to start.
pub(crate) fn replace_descriptors(request: &mut LaunchRequest) -> io::Result<TemporaryFiles> {
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let mut files = TemporaryFiles::default();
    let extra: Vec<(ShellFd, OpenFile)> = request
        .open_files
        .iter_fds()
        .filter(|(fd, _)| *fd > OpenFiles::STDERR_FD)
        .map(|(fd, file)| (fd, file.clone()))
        .collect();
    for (fd, mut file) in extra {
        request.open_files.remove_fd(fd);
        let name = format!("/dev/fd/{fd}");
        let Some(argument) = request.args.iter_mut().find(|arg| arg.ends_with(&name)) else {
            continue;
        };
        if !matches!(file, OpenFile::PipeReader(_)) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "programs can't write to `>(...)` or a descriptor's path on Windows",
            ));
        }
        let path = std::env::temp_dir().join(format!(
            "brush-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut copy = std::fs::File::create(&path)?;
        files.0.push(path.clone());
        io::copy(&mut file, &mut copy)?;
        argument.truncate(argument.len() - name.len());
        argument.push_str(&path.to_string_lossy());
    }
    Ok(files)
}
