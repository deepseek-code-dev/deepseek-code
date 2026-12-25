use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::io::{ErrorKind, Read};
use std::os::fd::OwnedFd;
use std::os::unix::{net::UnixStream, process::CommandExt};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

const OUTPUT_LIMIT: usize = 16 * 1024;

struct ProcessGroup(Child);

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // process_group(0) made the child its group leader. Also stop descendants
        // that kept the output socket open after Bash exited.
        unsafe { libc::killpg(self.0.id() as libc::pid_t, libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

pub fn execute(command: &str, timeout: Duration) -> Result<Value> {
    let interrupted = Arc::new(AtomicBool::new(false));
    let handler = signal_hook::flag::register(libc::SIGINT, interrupted.clone())?;
    let result = capture(command, timeout, &interrupted);
    signal_hook::low_level::unregister(handler);
    result
}

fn capture(command: &str, timeout: Duration, interrupted: &AtomicBool) -> Result<Value> {
    let (mut reader, writer) = UnixStream::pair()?;
    reader.set_read_timeout(Some(Duration::from_millis(50)))?;
    let mut group = ProcessGroup(
        Command::new("/bin/bash")
            .args(["--noprofile", "--norc", "-c", command])
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(OwnedFd::from(writer.try_clone()?))
            .stderr(OwnedFd::from(writer))
            .spawn()
            .context("Cannot start /bin/bash")?,
    );
    let start = Instant::now();
    let mut output = Vec::new();
    let mut buf = [0; 4096];
    let mut truncated = false;
    let status = loop {
        if interrupted.load(Ordering::Relaxed) {
            return Err(crate::agent::Stop("Bash interrupted").into());
        }
        ensure!(start.elapsed() < timeout, "Bash timed out");
        match reader.read(&mut buf) {
            Ok(0) => {
                if let Some(status) = group.0.try_wait()? {
                    break status;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(n) => {
                let keep = n.min(OUTPUT_LIMIT - output.len());
                output.extend_from_slice(&buf[..keep]);
                truncated |= keep < n;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e.into()),
        }
    };
    Ok(
        json!({"exit_code":status.code(), "output":String::from_utf8_lossy(&output), "truncated":truncated}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_output_and_exit_status() -> Result<()> {
        let result = execute("printf '%020000d' 0 >&2; exit 7", Duration::from_secs(3))?;
        assert_eq!(result["output"].as_str().unwrap().len(), OUTPUT_LIMIT);
        assert_eq!(result["truncated"], true);
        assert_eq!(result["exit_code"], 7);
        Ok(())
    }

    #[test]
    fn timeout_stops_the_group_even_with_a_pipe_held_by_a_child() {
        let start = Instant::now();
        let error = execute("sleep 10 & wait", Duration::from_millis(100)).unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
