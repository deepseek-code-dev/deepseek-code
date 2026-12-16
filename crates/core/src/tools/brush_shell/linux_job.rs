use super::{Arc, BrushJob, ChildProcess, DefaultProcessLauncher, LaunchRequest, ProcessLauncher};
use brush_core::processes::ProcessGroup;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::sync::Mutex;
use tokio::sync::watch;

/// Linux retains a `struct pid` (not just its number) as the process-group
/// owner of a pipe. This also works before Linux 6.9's group pidfd signals.
/// Once the leader is reaped it is unsafe to look up the numeric PGID to
/// send a signal: its original group might be empty and the number reused.
struct Group {
    pgid: i32,
    reader: io::PipeReader,
    writer: io::PipeWriter,
}

fn fcntl(reader: &io::PipeReader, cmd: libc::c_int, arg: libc::c_int) -> io::Result<()> {
    if unsafe { libc::fcntl(reader.as_raw_fd(), cmd, arg) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

impl Group {
    fn terminate(mut self) -> io::Result<()> {
        // The pipe has no other readers/writers and is empty. Enable the
        // read-ready signal only here, never on ordinary job/descriptor drop.
        fcntl(&self.reader, libc::F_SETFL, libc::O_ASYNC)?;
        self.writer.write_all(&[1])
    }

    fn possibly_live(&self) -> bool {
        // Probe only; a reused number can retain an unnecessary descriptor
        // but can never redirect the signal delivered through it.
        let exists = unsafe { libc::kill(-self.pgid, 0) } == 0;
        exists || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
}

pub(super) struct Job {
    groups: Mutex<Vec<Group>>,
    stopped: watch::Sender<bool>,
}

impl BrushJob {
    pub(crate) fn new() -> Option<Arc<Self>> {
        Some(Arc::new(Self {
            linux: Job {
                groups: Mutex::default(),
                stopped: watch::channel(false).0,
            },
        }))
    }

    pub(crate) fn stop(&self) -> io::Result<()> {
        let mut groups = self.linux.groups.lock().unwrap_or_else(|e| e.into_inner());
        self.linux.stopped.send_replace(true);
        let mut result = Ok(());
        for group in groups.drain(..) {
            if let Err(error) = group.terminate() {
                result = Err(error);
            }
        }
        result
    }

    pub(crate) fn terminate(&self) {
        if let Err(error) = self.stop() {
            tracing::warn!(%error, "Could not stop brush process group");
        }
    }

    pub(super) async fn run_until_stopped<T>(
        &self,
        run: impl std::future::Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        let mut rx = self.linux.stopped.subscribe();
        tokio::select! {
            biased;
            _ = rx.wait_for(|stopped| *stopped) => anyhow::bail!("brush job stopped"),
            result = run => result,
        }
    }
}

impl Job {
    pub(super) fn spawn(
        &self,
        mut request: LaunchRequest,
        exempt: bool,
    ) -> io::Result<ChildProcess> {
        let mut groups = self.groups.lock().unwrap_or_else(|e| e.into_inner());
        if *self.stopped.borrow() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "brush job stopped",
            ));
        }
        if exempt {
            return DefaultProcessLauncher.spawn(request);
        }
        groups.retain(Group::possibly_live);
        let (reader, writer) = io::pipe()?;
        // Linux F_SETSIG selects the signal for O_ASYNC instead of SIGIO.
        const F_SETSIG: libc::c_int = 10;
        fcntl(&reader, F_SETSIG, libc::SIGKILL)?;
        request.process_group = ProcessGroup::New {
            take_foreground: false,
        };
        let child = DefaultProcessLauncher.spawn(request)?;
        // No caller can have waited/reaped this child yet. Bind the group
        // reference before publishing it or allowing cancellation to proceed.
        let pgid = child
            .pid()
            .filter(|&pid| pid > 1 && child.pgid() == Some(pid))
            .ok_or_else(|| io::Error::other("brush did not create a private process group"))?;
        if let Err(error) = fcntl(&reader, libc::F_SETOWN, -pgid) {
            unsafe { libc::kill(-pgid, libc::SIGKILL) };
            return Err(error);
        }
        groups.push(Group {
            pgid,
            reader,
            writer,
        });
        Ok(child)
    }
}
