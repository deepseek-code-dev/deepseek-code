//! In-process POSIX/Bash shell execution powered by `brush-core`,
//! `brush-builtins`, and `brush-coreutils-builtins`. Cancellation uses a Windows
//! Job Object or private Linux process groups to stop managed descendants.
use anyhow::{anyhow, Result};
use brush_builtins::ShellBuilderExt as _;
use brush_core::builtins::{
    Builtin, ContentOptions, ContentType, Invocation, ParseArgs, Registration, UsageError,
};
use brush_core::commands::{compose_launch_request, ProgramEnvironment};
use brush_core::extensions::{
    DefaultErrorFormatter, DefaultProcessLauncher, ProcessLauncher,
    ShellExtensionsImpl, TaskSpawner,
};
use brush_core::tasks::TaskHandle;
use brush_core::openfiles::{self, OpenFile, OpenFiles};
use brush_core::processes::{ChildProcess, LaunchRequest, ProcessWaitResult};
use brush_core::{
    ExecutionContext, ExecutionResult, ProfileLoadBehavior, RcLoadBehavior, Shell, ShellFd,
};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
mod linux_job;
mod managed_exec;
pub(super) mod no_match;
mod process_builtins;
mod script_thread;
mod vault_builtin;
#[cfg(test)]
mod bash_compat_tests;
#[cfg(test)]
mod worker_env_tests;

/// Public CLI subcommand used when `dcl` re-enters itself to run one bundled
/// uutils coreutil with full OS stdio piping and redirection.
pub const APPLET_SUBCOMMAND: &str = "applet";

/// Public CLI subcommand used when running the built-in `brush` shell as a
/// standalone child process (for `detach: true`, OS sandbox, or direct user
/// invocation via `dcl brush -c "<script>"`).
pub const BRUSH_SUBCOMMAND: &str = "brush";

static BUNDLED_COREUTILS_ENABLED: AtomicBool = AtomicBool::new(false);

/// Call at startup from binaries (such as `dcl`) that run the built-in
/// `brush` shell, so bundled coreutils are resolvable.
pub fn enable_bundled_coreutils() {
    BUNDLED_COREUTILS_ENABLED.store(true, Ordering::Release);
}

/// Whether the host binary registered support for internal `brush` roles.
pub fn internal_role_enabled() -> bool {
    BUNDLED_COREUTILS_ENABLED.load(Ordering::Acquire)
}

/// Runs `<exe> tool|brush|applet …` re-entries before the host binary starts up.
///
/// Brush runs as a child of the host executable for detached and sandboxed Bash
/// calls, so every binary that hosts the engine (`dcl`, Desktop, `dc-server`)
/// calls this first. Returns the exit code when the arguments named a role;
/// `None` (including bare or `--help` forms) lets the host parse them itself.
pub fn run_internal_role_from_args() -> Option<i32> {
    let raw_args: Vec<OsString> = std::env::args_os().collect();
    let sub = raw_args.get(1)?.to_str()?;
    let rest = &raw_args[2..];
    let bare_or_help = rest.is_empty()
        || (rest.len() == 1
            && rest[0]
                .to_str()
                .is_some_and(|arg| matches!(arg, "-h" | "--help")));
    match sub {
        "tool" => {
            let tool = rest.first()?.to_str()?;
            if !matches!(tool, "glob" | "grep" | "read") {
                return None;
            }
            let forwarded: Vec<String> = rest[1..]
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            Some(run_dc_tool_from_env(tool, &forwarded))
        }
        "brush" if !bare_or_help => Some(run_brush_subcommand(rest)),
        APPLET_SUBCOMMAND if !bare_or_help => Some(dispatch_applet(rest, true)),
        _ => None,
    }
}

/// Entrypoint for the public `dcl brush [-o pipefail] -c <command>` subcommand.
pub fn run_brush_subcommand(args: &[OsString]) -> i32 {
    enable_bundled_coreutils();
    run_exec_role(args)
}

/// None: iOS starts no process for them.
#[cfg(target_os = "ios")]
fn bundled_utility_names() -> Vec<String> {
    Vec::new()
}

#[cfg(target_os = "ios")]
fn dispatch_applet(_: &[OsString], _: bool) -> i32 {
    eprintln!("dcl applet: {}", crate::subprocess::MESSAGE);
    127
}

/// Extra cross-platform GNU utilities bundled alongside `uutils/coreutils`.
#[cfg(not(target_os = "ios"))]
const EXTRA_BUNDLED_UTILITIES: &[&str] = &["find", "xargs"];

#[cfg(not(target_os = "ios"))]
fn bundled_utility_names() -> Vec<String> {
    let mut names: Vec<String> = brush_coreutils_builtins::bundled_commands()
        .into_keys()
        .collect();
    for &extra in EXTRA_BUNDLED_UTILITIES {
        if !names.iter().any(|n| n == extra) {
            names.push(extra.to_owned());
        }
    }
    // GNU coreutils' hostname lacks the -I of the one Linux systems install.
    if ["/bin/hostname", "/usr/bin/hostname"]
        .iter()
        .any(|path| std::path::Path::new(path).exists())
    {
        names.retain(|name| name != "hostname");
    }
    names
}

/// Dispatch a bundled coreutil invocation (`args[0]` is the utility name,
/// e.g. `"ls"` or `"find"`). Returns the process exit code.
pub fn run_bundled_coreutil(args: &[OsString]) -> i32 {
    dispatch_applet(args, false)
}

#[cfg(not(target_os = "ios"))]
fn dispatch_applet(args: &[OsString], at_startup: bool) -> i32 {
    let Some(name) = args.first().and_then(|s| s.to_str()) else {
        eprintln!("dcl applet: missing utility name");
        return 2;
    };
    if name == "find" {
        let owned: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        let deps = findutils::find::StandardDependencies::new();
        return findutils::find::find_main(&refs, &deps);
    }
    if name == "xargs" {
        let owned: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        return findutils::xargs::xargs_main(&refs);
    }
    let registry = brush_coreutils_builtins::bundled_commands();
    let Some(entry) = registry.get(name) else {
        eprintln!("dcl applet: unknown bundled utility '{name}'");
        return 127;
    };
    // Both uucore::util_name() and some utilities' own diagnostics read the
    // process argv[0], not the argument iterator supplied to the registry.
    if std::env::args_os().next().as_ref() == args.first() {
        return entry(args.to_vec());
    }

    // The public applet CLI and Brush launchers without arg0 support arrive
    // with the host's name. Exec::arg0 sets it on Windows as well as Unix.
    let run = || -> std::io::Result<i32> {
        let cmd = subprocess::Exec::cmd(crate::executable::installed()?)
            .arg0(name)
            .arg(APPLET_SUBCOMMAND)
            .args(args.iter().cloned());
        #[cfg(unix)]
        if at_startup {
            // Keep the standalone applet PID and signal semantics. Never
            // replace a host that has already started its runtime.
            use subprocess::ExecExt;
            return cmd
                .exec_replace()
                .map(|never| match never {})
                .map_err(crate::executable::start_error);
        }
        #[cfg(not(unix))]
        let _ = at_startup;
        let status = cmd.join().map_err(crate::executable::start_error)?;
        Ok(match (status.code(), status.signal()) {
            (Some(code), _) => code as i32,
            (_, Some(signal)) => 128 + signal,
            _ => 1,
        })
    };
    run().unwrap_or_else(|err| {
        eprintln!("{name}: {err}");
        1
    })
}

/// A detached command leads a session of its own, and callers know only the pid
/// of this shell. Stopping the shell must stop what it runs as well, so pass the
/// signal on to the whole group, this process included.
#[cfg(unix)]
fn stop_with_children() {
    extern "C" fn stop_group(signal: libc::c_int) {
        // Only async-signal-safe calls are allowed here.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::kill(0, signal);
        }
    }
    let own = unsafe { libc::getpid() };
    if unsafe { libc::getsid(0) } != own || unsafe { libc::getpgrp() } != own {
        return;
    }
    let handler: extern "C" fn(libc::c_int) = stop_group;
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        unsafe { libc::signal(signal, handler as libc::sighandler_t) };
    }
}

fn run_exec_role(args: &[OsString]) -> i32 {
    #[cfg(unix)]
    stop_with_children();
    let mut pipefail = true;
    let mut report = false;
    let mut cwd_output = None;
    let mut command: Option<String> = None;
    let mut i = 0;
    // A shim that a system shell runs: one command, with its arguments as they are.
    let shim = args.first().is_some_and(|arg| arg == SHIM_FLAG);
    if shim {
        let quoted = args[1..]
            .iter()
            .map(|arg| format!("'{}'", arg.to_string_lossy().replace('\'', r"'\''")));
        command = Some(quoted.collect::<Vec<_>>().join(" "));
        i = args.len();
    }
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        match arg.as_ref() {
            "--cwd-output" if i + 1 < args.len() => {
                cwd_output = Some(std::path::PathBuf::from(&args[i + 1]));
                i += 2;
                continue;
            }
            "-o" => {
                if let Some(opt) = args.get(i + 1).and_then(|v| v.to_str()) {
                    if opt == "pipefail" {
                        pipefail = true;
                    }
                    if opt == no_match::REPORT {
                        report = true;
                    }
                    i += 2;
                    continue;
                }
            }
            "-c" => {
                if let Some(cmd) = args.get(i + 1) {
                    command = Some(cmd.to_string_lossy().into_owned());
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let Some(script) = command else {
        eprintln!("brush: missing -c <command>");
        return 2;
    };
    let cwd = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("brush: cannot determine working directory: {err}");
            return 1;
        }
    };
    let launcher = match super::brush_mcp::bridge_from_env().filter(|_| shim) {
        Some((addr, token)) => LaunchMode::Sandboxed(super::vault::Client::Host { addr, token }),
        None => LaunchMode::Standalone,
    };
    #[cfg(unix)]
    let launcher = if args
        .get(i + 2)
        .is_some_and(|v| v == super::vault::bridge::FLAG)
    {
        match super::vault::bridge::Client::from_stdin() {
            Ok(client) => LaunchMode::Sandboxed(super::vault::Client::Channel(client)),
            Err(_) => {
                eprintln!("brush: Vault channel unavailable");
                return 1;
            }
        }
    } else {
        launcher
    };
    let script = script_thread::run(async move {
        // `dcl brush` runs as a standalone child process (for `detach: true`,
        // OS sandbox, or direct CLI invocation). Its caller owns any Job Object
        // lifecycle; wrapping children in a kill-on-close BrushJob here would
        // immediately kill detached daemons (e.g. `dsb server start`) as soon as
        // the launcher command exits.
        let bridge_ctx = match super::brush_mcp::bridge_from_env() {
            Some((addr, token)) => super::brush_mcp::connect_bridge(&addr, &token)
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let run = super::brush_mcp::scope(bridge_ctx, async move {
            let mut shell = match build_brush_shell(cwd, launcher, pipefail).await {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("brush: {err}");
                    return 1;
                }
            };
            match shell.run_dash_c_command(script.clone()).await {
                Ok(res) => {
                    let exited = res.is_exit();
                    if let Some(note) = exited.then(|| no_match::stopped(&shell, &script)).flatten() {
                        eprintln!("{note}");
                    }
                    if let Some(path) = cwd_output.filter(|_| !exited) {
                        use std::io::Write;
                        if let Ok(mut file) = std::fs::File::create_new(path) {
                            let _ = writeln!(file, "{}", shell.working_dir().display());
                        }
                    }
                    let code = vault_builtin::exit_code(&shell, res);
                    if report && !exited {
                        no_match::encode(code, no_match::reason(&shell))
                    } else {
                        code
                    }
                }
                Err(err) => {
                    eprintln!("brush: {err}");
                    1
                }
            }
        });
        super::shell_files::REMOTE.scope(super::shell_files::remote(), run).await
    });
    script.blocking_recv().unwrap_or_else(|_| {
        eprintln!("brush: stopped unexpectedly");
        1
    })
}

/// Dedicated OS process-tree tracker for one `brush` execution.
///
/// On Windows, wraps a dedicated Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)
/// so every external process (and all of its descendants) spawned by this
/// `brush` invocation is terminated cleanly on cancel/timeout/drop without
/// affecting the host `dcl` process.
pub(crate) struct BrushJob {
    #[cfg(windows)]
    handle: isize,
    #[cfg(target_os = "linux")]
    linux: linux_job::Job,
    #[cfg(not(any(windows, target_os = "linux")))]
    pids: std::sync::Mutex<Vec<i32>>,
    /// Set once by `terminate`. The script and its tasks run in this process,
    /// so they watch this to end themselves.
    stopped: tokio::sync::watch::Sender<bool>,
    script: std::sync::OnceLock<std::sync::Weak<brush_core::scripts::ScriptProcess>>,
}

impl BrushJob {
    /// Lets the script's own code see the stop; everything else watches `stopped`.
    fn watch_script(&self, script: &Arc<brush_core::scripts::ScriptProcess>) {
        let _ = self.script.set(Arc::downgrade(script));
        if *self.stopped.borrow() {
            script.signal(brush_core::scripts::SIGKILL);
        }
    }

    fn stop_script(&self) {
        self.stopped.send_replace(true);
        if let Some(script) = self.script.get().and_then(std::sync::Weak::upgrade) {
            script.signal(brush_core::scripts::SIGKILL);
        }
    }

    /// Runs `run` until it finishes or the job is stopped (`None`).
    fn until_stopped<F: std::future::Future>(
        self: &Arc<Self>,
        run: F,
    ) -> impl std::future::Future<Output = Option<F::Output>> + use<F> {
        let job = self.clone();
        async move {
            let mut stopped = job.stopped.subscribe();
            let stop = async move {
                let _ = stopped.wait_for(|stopped| *stopped).await;
            };
            tokio::select! {
                biased;
                _ = stop => None,
                result = run => Some(result),
            }
        }
    }
}

#[cfg(windows)]
impl BrushJob {
    pub(crate) fn new() -> Option<Arc<Self>> {
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let handle = CreateJobObjectW(None, None).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // Allow background daemons (such as `dsb` or `adb` server) that explicitly
            // request `CREATE_BREAKAWAY_FROM_JOB` to outlive a foreground command while
            // still terminating normal descendant trees on cancel/timeout/drop.
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            let _ = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            Some(Arc::new(Self {
                handle: handle.0 as isize,
                stopped: Default::default(),
            script: Default::default(),
            }))
        }
    }

    pub(crate) fn assign_pid(&self, pid: i32) {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };
        let Ok(pid) = u32::try_from(pid) else {
            return;
        };
        unsafe {
            if let Ok(proc_handle) =
                OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)
            {
                let _ = AssignProcessToJobObject(
                    HANDLE(self.handle as *mut std::ffi::c_void),
                    proc_handle,
                );
                let _ = CloseHandle(proc_handle);
            }
        }
    }

    pub(crate) fn terminate(&self) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::TerminateJobObject;
        self.stop_script();
        unsafe {
            let _ = TerminateJobObject(HANDLE(self.handle as *mut std::ffi::c_void), 1);
        }
    }
}

#[cfg(windows)]
impl Drop for BrushJob {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        unsafe {
            let _ = CloseHandle(HANDLE(self.handle as *mut std::ffi::c_void));
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
impl BrushJob {
    pub(crate) fn new() -> Option<Arc<Self>> {
        Some(Arc::new(Self {
            pids: std::sync::Mutex::new(Vec::new()),
            stopped: Default::default(),
            script: Default::default(),
        }))
    }

    pub(crate) fn assign_pid(&self, pid: i32) {
        if let Ok(mut pids) = self.pids.lock() {
            pids.push(pid);
        }
    }

    pub(crate) fn terminate(&self) {
        self.stop_script();
        #[cfg(unix)]
        if let Ok(pids) = self.pids.lock() {
            for &pid in pids.iter() {
                if pid > 0 {
                    unsafe {
                        let _ = libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
        }
    }
}

#[derive(Clone)]
enum LaunchMode {
    Embedded(Option<Arc<BrushJob>>),
    /// A process of its own that reaches its host's Vault through the client.
    Sandboxed(super::vault::Client),
    Standalone,
}

impl Default for LaunchMode {
    fn default() -> Self {
        Self::Embedded(None)
    }
}

#[derive(Clone, Default)]
struct JobProcessLauncher {
    mode: LaunchMode,
    // Shared by pipeline and substitution clones, never by separate scripts.
    vault_failure: Arc<std::sync::OnceLock<&'static str>>,
}

/// Short-lived CLI clients that auto-spawn a persistent host daemon (e.g. `adb`
/// spawning `adb fork-server server` on TCP 5037 without `CREATE_BREAKAWAY_FROM_JOB`).
/// Leaving them out of the kill-on-close `BrushJob` keeps the daemon alive across calls.
fn is_persistent_daemon_client(program: &Path) -> bool {
    // Split on both separators: a Windows path is one component on Unix.
    let name = program.to_string_lossy();
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    stem.eq_ignore_ascii_case("adb")
}

impl ProcessLauncher for JobProcessLauncher {
    fn spawn(
        &self,
        mut request: LaunchRequest,
    ) -> std::result::Result<ChildProcess, std::io::Error> {
        crate::subprocess::check()?;
        vault_builtin::prepare(self, &mut request)?;
        let keep_daemon_alive = is_persistent_daemon_client(&request.program);
        #[cfg(target_os = "linux")]
        if let LaunchMode::Embedded(Some(job)) = &self.mode {
            return job.spawn(request, keep_daemon_alive);
        }
        let child = DefaultProcessLauncher.spawn(request)?;
        #[cfg(not(target_os = "linux"))]
        if !keep_daemon_alive {
            if let (LaunchMode::Embedded(Some(job)), Some(pid)) = (&self.mode, child.pid()) {
                job.assign_pid(pid);
            }
        }
        Ok(child)
    }

    fn exec(&self, mut request: LaunchRequest) -> std::io::Error {
        match &self.mode {
            LaunchMode::Standalone if self.vault_failure.get().is_some() => {
                std::io::Error::other("Cannot replace Brush after a Vault error.")
            }
            LaunchMode::Standalone => match vault_builtin::prepare(self, &mut request) {
                Ok(()) => DefaultProcessLauncher.exec(request),
                Err(error) => error,
            },
            _ => std::io::Error::other(
                "Cannot replace the session worker. The exec target was not started; earlier commands may have run. Do not replay the whole script.",
            ),
        }
    }
}

/// Starts pipeline stages, substitutions and `&` lists with the caller's
/// permissions. Dropping the script does not end them, so they also watch the
/// job themselves.
#[derive(Clone, Default)]
struct CarryTaskSpawner {
    job: Option<Arc<BrushJob>>,
}

impl CarryTaskSpawner {
    fn prepare<F: std::future::Future>(
        &self,
        future: F,
    ) -> impl std::future::Future<Output = Option<F::Output>> + use<F> {
        let future = super::path_scope::carry_future(future);
        let job = self.job.clone();
        async move {
            match job {
                Some(job) => job.until_stopped(future).await,
                None => Some(future.await),
            }
        }
    }
}

impl TaskSpawner for CarryTaskSpawner {
    fn spawn<F>(&self, future: F) -> TaskHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let task = script_thread::run_subshell(self.prepare(future));
        TaskHandle::from_future(async move {
            task.await
                .ok()
                .flatten()
                .ok_or_else(|| brush_core::ErrorKind::Interrupted.into())
        })
    }

    fn spawn_blocking<F>(
        &self,
        future: F,
    ) -> impl std::future::Future<Output = TaskHandle<F::Output>> + Send + use<F>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + Sync + 'static,
    {
        std::future::ready(self.spawn(future))
    }
}

type BrushExtensions =
    ShellExtensionsImpl<DefaultErrorFormatter, JobProcessLauncher, CarryTaskSpawner>;

/// Result of executing a command via `brush-core`.
#[derive(Debug)]
pub struct BrushOutput {
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub exit_code: i32,
    pub timed_out: bool,
    pub working_dir: PathBuf,
    pub duration_ms: u64,
    /// Why a nonzero `exit_code` is a result, such as a search without matches.
    pub no_failure: Option<&'static str>,
}

impl BrushOutput {
    /// 141: a pipeline's reader closed it early, as `head` does.
    pub fn succeeded(&self) -> bool {
        !self.timed_out && (matches!(self.exit_code, 0 | 141) || self.no_failure.is_some())
    }
}

struct BundledCoreutil {
    args: Vec<String>,
}

enum InProcess {
    Done(u8),
    /// The bundled version has to run, with this input if there is one.
    Restart(Option<std::fs::File>),
}

/// Runs the command without a process of its own, if it can.
fn run_in_process<SE: brush_core::ShellExtensions>(
    context: &ExecutionContext<'_, SE>,
    args: &[String],
) -> InProcess {
    use super::shell_commands as commands;
    let fallback = !crate::subprocess::off();
    let fd = |fd| context.try_fd(fd);
    let (stdin, stdout, stderr) =
        (fd(OpenFiles::STDIN_FD), fd(OpenFiles::STDOUT_FD), fd(OpenFiles::STDERR_FD));
    // On a terminal the output differs and may be asked for confirmation. A
    // reference to a secret is only filled in for a program.
    let terminal = [&stdin, &stdout].into_iter().flatten().any(is_terminal);
    let secret = args.iter().any(|arg| arg.contains("vault://") || arg.contains("vault-literal://"));
    let styled = context.command_name == "ls"
        && commands::LIST_STYLES.iter().any(|name| context.shell.env_str(name).is_some());
    if !commands::has(&context.command_name) || fallback && (terminal || secret || styled) {
        return InProcess::Restart(None);
    }
    let (Some(stdout), Some(mut stderr)) = (stdout, stderr) else {
        return InProcess::Restart(None);
    };
    let language = commands::language(|name| context.shell.env_str(name).map(|value| value.into_owned()));
    let ended = || context.shell.process().is_ended();
    let stdin = stdin.map(|file| commands::Stdin {
        file: match &file {
            OpenFile::File(file) if file.metadata().is_ok_and(|meta| meta.is_file()) => {
                file.try_clone().ok()
            }
            _ => None,
        },
        read: Box::new(file),
    });
    let name = context.command_name.as_str();
    let mut command = commands::Context {
        name,
        cwd: context.shell.working_dir(),
        stdin,
        out: std::io::BufWriter::with_capacity(64 * 1024, Box::new(stdout)),
        err: Box::new(stderr.clone()),
        ended: &ended,
        memory: if fallback { commands::MEMORY } else { 4 * commands::MEMORY },
        fallback,
        language,
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        commands::run(&mut command, args)
    }));
    // What a failed write left in the buffer must not be tried again.
    let _ = command.out.into_parts();
    let status = match result {
        Ok(Ok(status)) => status,
        Ok(Err(commands::Stop::Unsupported(what))) => {
            if fallback {
                return InProcess::Restart(None);
            }
            let _ = writeln!(stderr, "{name}: {what} is not supported while programs are turned off");
            2
        }
        Ok(Err(commands::Stop::TooLarge(input))) => {
            if fallback {
                return InProcess::Restart(Some(input));
            }
            let _ = writeln!(stderr, "{name}: the input is too large");
            2
        }
        Ok(Err(commands::Stop::Ended)) => 143,
        // As if ended by SIGPIPE.
        Ok(Err(commands::Stop::Output(error))) if error.kind() == std::io::ErrorKind::BrokenPipe => 141,
        Ok(Err(commands::Stop::Output(error))) => {
            let _ = writeln!(stderr, "{name}: write error: {}", commands::reason(&error));
            1
        }
        Err(_) => {
            let _ = writeln!(stderr, "{name}: stopped by an internal error");
            1
        }
    };
    InProcess::Done(status)
}

fn is_terminal(file: &OpenFile) -> bool {
    use std::io::IsTerminal as _;
    match file {
        OpenFile::Stdin(file) => file.is_terminal(),
        OpenFile::Stdout(file) => file.is_terminal(),
        OpenFile::Stderr(file) => file.is_terminal(),
        OpenFile::File(file) => file.is_terminal(),
        _ => false,
    }
}

impl ParseArgs for BundledCoreutil {
    fn content(
        name: &str,
        _content_type: ContentType,
        _options: &ContentOptions,
    ) -> std::result::Result<String, brush_core::Error> {
        Ok(format!("{name}: bundled coreutils command"))
    }

    fn parse(invocation: Invocation<'_>) -> std::result::Result<Self, UsageError> {
        Ok(Self {
            args: invocation.args().iter().map(ToString::to_string).collect(),
        })
    }
}

impl<SE: brush_core::ShellExtensions> Builtin<SE> for BundledCoreutil {
    type Error = brush_core::Error;

    async fn execute(
        self,
        mut context: ExecutionContext<'_, SE>,
    ) -> std::result::Result<ExecutionResult, Self::Error> {
        match run_in_process(&context, &self.args) {
            InProcess::Done(status) => return Ok(ExecutionResult::new(status)),
            InProcess::Restart(Some(input)) => {
                context.params.set_fd(OpenFiles::STDIN_FD, input.into());
            }
            InProcess::Restart(None) => {}
        }
        // `dcl applet` is a public CLI, not worker IPC. Using /proc/self/exe
        // here would also change Linux's process name from dcl to exe.
        let exe = crate::executable::installed()?;
        let mut launch_args = Vec::with_capacity(self.args.len() + 2);
        launch_args.push(APPLET_SUBCOMMAND.to_owned());
        launch_args.push(context.command_name.clone());
        launch_args.extend(self.args);

        let request = compose_launch_request(
            &context,
            &exe,
            &context.command_name,
            &launch_args,
            ProgramEnvironment::Command,
        );

        let mut child = context
            .shell
            .process_launcher()
            .spawn(request)
            .map_err(crate::executable::start_error)?;
        match child.wait().await? {
            ProcessWaitResult::Completed(res) => Ok(res),
            ProcessWaitResult::Stopped => Ok(ExecutionResult::new(148)),
        }
    }
}

/// Read-only in-process builtins (`dc-glob`, `dc-read`) that invoke
/// the engine's native `Glob`/`Read` implementations directly inside
/// `brush` so models can chain them with shell pipes and `&&`.
struct DcToolBuiltin {
    args: Vec<String>,
}

const DC_GLOB_USAGE: &str = "Usage: dc-glob <pattern> [pattern...] [--path <dir>]";
const DC_READ_USAGE: &str =
    "Usage: dc-read <file_path> [--offset <n>] [--limit <n>] [--pages <range>] [--allow-large] [--raw]\nAudio and video are attached to the Bash result as an overview; use the Read tool for a time range, frame rate or full resolution, and for images.";

/// Environment variable carrying trusted workspace roots into non-`brush`
/// `dcl tool` shims so external shells share the same read boundary.
pub const TOOL_ALLOWED_ROOTS_ENV: &str = "DEEPSEEK_CODE_TOOL_ALLOWED_ROOTS";

/// `1` when the session's mode lets those shims read any file, else `0`. Always
/// set, so that a dcl started from such a shell does not pass on its parent's.
pub const TOOL_READ_ANYWHERE_ENV: &str = "DEEPSEEK_CODE_TOOL_READ_ANYWHERE";

/// Whether the process's stdin is a pipe or regular file (as opposed to a TTY
/// or null device such as `NUL` / `/dev/null`).
fn process_stdin_is_piped() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::io::{AsHandle, AsRawHandle};
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_DISK, FILE_TYPE_PIPE};
        let raw = std::io::stdin().as_handle().as_raw_handle();
        let file_type = unsafe { GetFileType(HANDLE(raw)) };
        file_type == FILE_TYPE_PIPE || file_type == FILE_TYPE_DISK
    }
    #[cfg(unix)]
    {
        rustix::fs::fstat(std::io::stdin())
            .map(|st| {
                let ft = rustix::fs::FileType::from_raw_mode(st.st_mode);
                matches!(ft, rustix::fs::FileType::Fifo | rustix::fs::FileType::RegularFile)
            })
            .unwrap_or(false)
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

/// Execute `dc-glob`, `dc-read`, or `rg` directly (also used by the public
/// `dcl tool <glob|read|rg>` CLI subcommand and non-`brush` PATH shims).
pub fn run_dc_tool_cli(tool: &str, args: &[String], cwd: &str) -> Result<(String, String, i32)> {
    match tool {
        "glob" | "dc-glob" => run_dc_glob(args, cwd),
        "read" | "dc-read" => run_dc_read(args, cwd),
        "rg" => Ok(super::brush_rg::run(
            args,
            cwd,
            process_stdin_is_piped(),
            &|| false,
            || {
                let mut buf = Vec::new();
                std::io::stdin()
                    .take(CAPTURE_LIMIT as u64)
                    .read_to_end(&mut buf)
                    .map(|_| buf)
                    .map_err(|e| anyhow!("failed to read stdin: {e}"))
            },
        )),
        _ => Err(anyhow!("unknown built-in tool: {tool} (expected glob, read, or rg)")),
    }
}

/// Entrypoint for `dcl tool <glob|read|rg> [args...]`, writing stdout/stderr
/// and returning a POSIX exit code.
pub fn run_dc_tool_from_env(tool: &str, args: &[String]) -> i32 {
    if tool == "read" && super::shell_files::remote().is_some() {
        let mut command = vec![OsString::from(SHIM_FLAG), OsString::from("dc-read")];
        command.extend(args.iter().map(OsString::from));
        return run_brush_subcommand(&command);
    }
    let cwd = match std::env::current_dir() {
        Ok(dir) => dir.to_string_lossy().into_owned(),
        Err(err) => {
            eprintln!("dc-{tool}: cannot determine working directory: {err}");
            return 1;
        }
    };
    let roots: Vec<PathBuf> = std::env::var_os(TOOL_ALLOWED_ROOTS_ENV)
        .map(|raw| std::env::split_paths(&raw).collect())
        .unwrap_or_default();
    let anywhere = std::env::var_os(TOOL_READ_ANYWHERE_ENV).is_some_and(|value| value == "1");
    let outcome = super::path_scope::sync_read_anywhere(anywhere, || {
        if roots.is_empty() {
            run_dc_tool_cli(tool, args, &cwd)
        } else {
            super::path_scope::sync_scope_allowed(roots, || run_dc_tool_cli(tool, args, &cwd))
        }
    });
    match outcome {
        Ok((stdout, stderr, code)) => {
            if !stdout.is_empty() {
                let _ = std::io::stdout().write_all(stdout.as_bytes());
                let _ = std::io::stdout().flush();
            }
            if !stderr.is_empty() {
                let _ = std::io::stderr().write_all(stderr.as_bytes());
                let _ = std::io::stderr().flush();
            }
            code.clamp(0, 255)
        }
        Err(error) => {
            eprintln!("dc-{tool}: {error}");
            1
        }
    }
}

/// Create or refresh lightweight `dc-glob`, `dc-read`, and `rg` PATH shims
/// under `<data_dir>/state/tool-shims/` forwarding to `<dcl> tool <name>` for
/// non-`brush` shells (bash, zsh, Git Bash, PowerShell, cmd).
/// The commands a system shell gets, and the arguments that run them.
const SHIMS: [(&str, &str); 12] = [
    ("dc-lsp", "brush --command dc-lsp"),
    ("dc-edit", "brush --command dc-edit"),
    ("dc-write", "brush --command dc-write"),
    ("apply_patch", "brush --command apply_patch"),
    ("dc-apply-patch", "brush --command dc-apply-patch"),
    ("dc-glob", "tool glob"),
    ("dc-read", "tool read"),
    ("rg", "tool rg"),
    ("dc-todo-read", "brush --command dc-todo-read"),
    ("dc-todo-write", "brush --command dc-todo-write"),
    ("dc-vault", "brush --command dc-vault"),
    ("dc-repos", "brush --command dc-repos"),
];

/// Runs one built-in command: `dcl brush --command NAME [ARGS...]`.
const SHIM_FLAG: &str = "--command";

/// Makes the MCP commands available to a system shell. Returns their directory. A shim
/// whose tool is no longer active says so when it runs, so old ones stay.
pub(crate) fn ensure_mcp_shims(shim_dir: &Path, names: &[String]) -> Option<PathBuf> {
    let dir = shim_dir.join("mcp");
    std::fs::create_dir_all(&dir).ok()?;
    let exe = std::fs::read_to_string(shim_dir.join(".exe-path")).ok()?;
    for name in names {
        write_shim(&dir, name, exe.trim(), &format!("brush {SHIM_FLAG} {name}")).ok()?;
    }
    Some(dir)
}

/// Writes the scripts that run the executable with the given arguments and their
/// own. Another dcl version may have left different ones, so the content decides
/// whether to write, not whether a file exists.
fn write_shim(dir: &Path, name: &str, exe: &str, args: &str) -> std::io::Result<()> {
    let sh_exe = exe.replace('\\', "/").replace('\'', "'\"'\"'");
    let write = |file: String, body: String| {
        let path = dir.join(file);
        if std::fs::read(&path).is_ok_and(|saved| saved == body.as_bytes()) {
            return Ok(());
        }
        // Another call may run the shim right now, so replace it in one step.
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(body.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o755))?;
        }
        temp.persist(path)?;
        Ok::<_, std::io::Error>(())
    };
    write(
        name.to_owned(),
        format!("#!/bin/sh\nexec '{sh_exe}' {args} \"$@\"\n"),
    )?;
    if cfg!(windows) {
        write(
            format!("{name}.cmd"),
            format!("@echo off\r\n\"{exe}\" {args} %*\r\n"),
        )?;
    }
    Ok(())
}

/// Puts the directories in front of PATH and passes on what `dc-read` may read.
pub(crate) fn tool_shim_env(mut paths: Vec<PathBuf>) -> Vec<(&'static str, OsString)> {
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let mut env = Vec::new();
    env.extend(std::env::join_paths(paths).ok().map(|path| ("PATH", path)));
    let anywhere = super::path_scope::shell_reads_anywhere();
    env.push((TOOL_READ_ANYWHERE_ENV, if anywhere { "1" } else { "0" }.into()));
    let allowed = super::path_scope::allowed_roots();
    if !allowed.is_empty() {
        env.extend(std::env::join_paths(allowed).ok().map(|roots| (TOOL_ALLOWED_ROOTS_ENV, roots)));
    }
    env
}

/// Makes the built-in commands available to a system shell. Returns their directory.
pub fn ensure_non_brush_tool_shims(data_dir: &Path) -> Option<PathBuf> {
    if !internal_role_enabled() {
        return None;
    }
    let exe = crate::executable::installed().ok()?;
    let exe_str = exe.to_string_lossy().into_owned();
    let dir = data_dir.join("state").join("tool-shims");
    let marker = dir.join(".exe-path");
    std::fs::create_dir_all(&dir).ok()?;
    let _ = std::fs::remove_file(dir.join("dc-grep"));
    let _ = std::fs::remove_file(dir.join("dc-grep.cmd"));
    for (name, args) in SHIMS {
        write_shim(&dir, name, &exe_str, args).ok()?;
    }
    let current = format!("{exe_str}\n");
    if std::fs::read_to_string(&marker).ok().as_deref() != Some(current.as_str()) {
        std::fs::write(&marker, current).ok()?;
    }
    Some(dir)
}

const DC_TOOL_BUILTINS: [&str; 7] = [
    "dc-glob",
    "dc-read",
    "dc-lsp",
    "dc-edit",
    "dc-write",
    "apply_patch",
    "dc-apply-patch",
];

impl ParseArgs for DcToolBuiltin {
    fn content(
        name: &str,
        _content_type: ContentType,
        _options: &ContentOptions,
    ) -> std::result::Result<String, brush_core::Error> {
        let usage = match name {
            "dc-glob" => DC_GLOB_USAGE,
            "dc-read" => DC_READ_USAGE,
            "dc-lsp" => super::shell_files::LSP_USAGE,
            _ => super::shell_files::USAGE,
        };
        Ok(usage.to_owned())
    }

    fn parse(invocation: Invocation<'_>) -> std::result::Result<Self, UsageError> {
        Ok(Self {
            args: invocation.args().iter().map(ToString::to_string).collect(),
        })
    }
}

fn take_opt_value(args: &[String], index: &mut usize, flag: &str) -> Result<String> {
    if let Some((_, val)) = args[*index].split_once('=') {
        return Ok(val.to_owned());
    }
    let next = *index + 1;
    let Some(val) = args.get(next) else {
        return Err(anyhow!("missing value for {flag}"));
    };
    *index = next;
    Ok(val.clone())
}

fn parse_usize_opt(args: &[String], index: &mut usize, flag: &str) -> Result<usize> {
    let raw = take_opt_value(args, index, flag)?;
    raw.parse::<usize>()
        .map_err(|_| anyhow!("invalid integer for {flag}: {raw}"))
}

fn run_dc_glob(args: &[String], cwd: &str) -> Result<(String, String, i32)> {
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        return Ok((format!("{DC_GLOB_USAGE}\n"), String::new(), 0));
    }
    let mut patterns = Vec::new();
    let mut path: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            patterns.extend(args[i + 1..].iter().cloned());
            break;
        } else if arg == "--path" || arg == "-p" || arg.starts_with("--path=") {
            path = Some(take_opt_value(args, &mut i, "--path")?);
        } else if arg.starts_with('-') {
            return Err(anyhow!("unknown option: {arg}\n{DC_GLOB_USAGE}"));
        } else {
            patterns.push(arg.to_owned());
        }
        i += 1;
    }
    if patterns.is_empty() {
        return Err(anyhow!("pattern required\n{DC_GLOB_USAGE}"));
    }
    let mut input = serde_json::Map::new();
    if patterns.len() == 1 {
        input.insert("pattern".into(), serde_json::json!(patterns[0]));
    } else {
        input.insert("patterns".into(), serde_json::json!(patterns));
    }
    if let Some(dir) = path {
        input.insert("path".into(), serde_json::json!(dir));
    }
    let result = super::search::glob(serde_json::Value::Object(input), cwd)?;
    let mut stdout = String::new();
    if let Some(files) = result.get("files").and_then(serde_json::Value::as_array) {
        for file in files.iter().filter_map(serde_json::Value::as_str) {
            stdout.push_str(file);
            stdout.push('\n');
        }
    }
    let mut stderr = String::new();
    if result.get("truncated").and_then(serde_json::Value::as_bool) == Some(true) {
        if let Some(count) = result.get("count").and_then(serde_json::Value::as_u64) {
            stderr.push_str(&format!(
                "dc-glob: truncated to first {count} matches; narrow the pattern or --path\n"
            ));
        }
    }
    Ok((stdout, stderr, 0))
}

fn run_dc_read(args: &[String], cwd: &str) -> Result<(String, String, i32)> {
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        return Ok((format!("{DC_READ_USAGE}\n"), String::new(), 0));
    }
    let result = super::read::execute(dc_read_input(args)?, cwd)?;
    read_output(&result)
}

pub(super) fn dc_read_input(args: &[String]) -> Result<serde_json::Value> {
    let mut file_path: Option<String> = None;
    let mut input = serde_json::Map::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            if let Some(path) = args.get(i + 1) {
                file_path = Some(path.clone());
            }
            break;
        } else if arg == "--offset" || arg.starts_with("--offset=") {
            input.insert(
                "offset".into(),
                serde_json::json!(parse_usize_opt(args, &mut i, "--offset")?),
            );
        } else if arg == "--limit" || arg.starts_with("--limit=") {
            input.insert(
                "limit".into(),
                serde_json::json!(parse_usize_opt(args, &mut i, "--limit")?),
            );
        } else if arg == "--pages" || arg.starts_with("--pages=") {
            input.insert(
                "pages".into(),
                serde_json::json!(take_opt_value(args, &mut i, "--pages")?),
            );
        } else if arg == "--allow-large" {
            input.insert("allow_large".into(), serde_json::json!(true));
        } else if arg == "--raw" {
            input.insert("raw".into(), serde_json::json!(true));
        } else if arg.starts_with('-') {
            return Err(anyhow!("unknown option: {arg}\n{DC_READ_USAGE}"));
        } else if file_path.is_none() {
            file_path = Some(arg.to_owned());
        } else {
            return Err(anyhow!("unexpected extra argument: {arg}\n{DC_READ_USAGE}"));
        }
        i += 1;
    }
    let Some(path) = file_path else {
        return Err(anyhow!("file_path required\n{DC_READ_USAGE}"));
    };
    input.insert("file_path".into(), serde_json::json!(path));
    Ok(serde_json::Value::Object(input))
}

fn read_output(result: &serde_json::Value) -> Result<(String, String, i32)> {
    if result.get("__image").is_some() {
        return Err(anyhow!(
            "image files cannot be rendered as shell stdout; use the native Read tool instead"
        ));
    }
    let mut stdout = result
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if !stdout.is_empty() && !stdout.ends_with('\n') {
        stdout.push('\n');
    }
    let mut stderr = String::new();
    if let Some(warning) = result.get("warning").and_then(serde_json::Value::as_str) {
        stderr.push_str(warning);
        if !stderr.ends_with('\n') {
            stderr.push('\n');
        }
    }
    Ok((stdout, stderr, 0))
}

impl<SE: brush_core::ShellExtensions> Builtin<SE> for DcToolBuiltin {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: ExecutionContext<'_, SE>,
    ) -> std::result::Result<ExecutionResult, Self::Error> {
        let name = context.command_name.clone();
        let cwd = context.shell.working_dir().to_string_lossy().into_owned();
        let outcome = match name.as_str() {
            "dc-glob" => run_dc_glob(&self.args, &cwd),
            "dc-read" if super::shell_files::connected()
                && !self.args.iter().any(|s| matches!(s.as_str(), "--help" | "-h")) => {
                super::shell_files::run(&name, &self.args, &cwd, context.stdin()).await
                    .and_then(|output| read_output(&serde_json::from_str(&output)?))
            }
            "dc-read" => run_dc_read(&self.args, &cwd),
            _ => super::shell_files::run(&name, &self.args, &cwd, context.stdin()).await
                .map(|text| (format!("{text}\n"), String::new(), 0)),
        };
        match outcome {
            Ok((stdout, stderr, code)) => {
                if !stdout.is_empty() {
                    let _ = context.stdout().write_all(stdout.as_bytes());
                }
                if !stderr.is_empty() {
                    let _ = context.stderr().write_all(stderr.as_bytes());
                }
                Ok(ExecutionResult::new(code.clamp(0, 255) as u8))
            }
            Err(error) => {
                let _ = writeln!(context.stderr(), "{name}: {error}");
                Ok(ExecutionResult::new(1))
            }
        }
    }
}

/// In-process ripgrep (`rg`) builtin for `brush`, backed by `grep-regex`,
/// `grep-searcher`, `grep-printer`, and `ignore`.
struct RgBuiltin {
    args: Vec<String>,
}

impl ParseArgs for RgBuiltin {
    fn content(
        _name: &str,
        _content_type: ContentType,
        _options: &ContentOptions,
    ) -> std::result::Result<String, brush_core::Error> {
        Ok(super::brush_rg::USAGE.to_owned())
    }

    fn parse(invocation: Invocation<'_>) -> std::result::Result<Self, UsageError> {
        let mut args: Vec<_> = invocation.args().iter().map(ToString::to_string).collect();
        deepseek_code_vault::References::decode_search_literals(&mut args);
        Ok(Self { args })
    }
}

impl<SE: brush_core::ShellExtensions> Builtin<SE> for RgBuiltin {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: ExecutionContext<'_, SE>,
    ) -> std::result::Result<ExecutionResult, Self::Error> {
        let cwd = context.shell.working_dir().to_string_lossy().into_owned();
        let stdin_is_piped = match context.try_fd(OpenFiles::STDIN_FD) {
            Some(OpenFile::PipeReader(_)) => true,
            Some(OpenFile::File(f)) => f.metadata().map(|m| m.is_file()).unwrap_or(false),
            _ => false,
        };
        let stop = || context.shell.process().is_ended();
        let output = match (context.try_fd(OpenFiles::STDOUT_FD), context.shell.open_files().try_fd(OpenFiles::STDOUT_FD)) {
            _ if context.shell.in_substitution() => super::brush_rg::Output::Data,
            (Some(OpenFile::File(f)), _) if f.metadata().is_ok_and(|m| m.is_file()) => super::brush_rg::Output::Data,
            // A pipeline stage writes to a pipe of its own.
            (Some(OpenFile::PipeWriter(to)), Some(OpenFile::PipeWriter(shell))) if !Arc::ptr_eq(&to, shell) => {
                super::brush_rg::Output::Pipe
            }
            _ => super::brush_rg::Output::Reader,
        };
        let (stdout, stderr, code) = super::brush_rg::run_in(&self.args, &cwd, stdin_is_piped, output, &stop, || {
            let mut buf = Vec::new();
            context
                .stdin()
                .take(CAPTURE_LIMIT as u64)
                .read_to_end(&mut buf)
                .map(|_| buf)
                .map_err(|e| anyhow!("failed to read stdin: {e}"))
        });
        if !stdout.is_empty() {
            let _ = context.stdout().write_all(stdout.as_bytes());
        }
        if !stderr.is_empty() {
            let _ = context.stderr().write_all(stderr.as_bytes());
        }
        Ok(ExecutionResult::new(code.clamp(0, 255) as u8))
    }
}

/// In-process `brush` builtin exposing active `mcp__<server>__<tool>` tools as
/// `<server>__<tool>` commands so models can chain multiple MCP calls with
/// shell pipes, variables, and `&&`.
struct McpToolBuiltin {
    args: Vec<String>,
}

impl ParseArgs for McpToolBuiltin {
    fn content(
        name: &str,
        _content_type: ContentType,
        _options: &ContentOptions,
    ) -> std::result::Result<String, brush_core::Error> {
        if let Some(ctx) = super::brush_mcp::current() {
            if let Some(tool) = ctx.tools.get(name) {
                return Ok(super::brush_mcp::format_usage(name, tool));
            }
        }
        Ok(format!("{name}: MCP tool command"))
    }

    fn parse(invocation: Invocation<'_>) -> std::result::Result<Self, UsageError> {
        Ok(Self {
            args: invocation.args().iter().map(ToString::to_string).collect(),
        })
    }
}

fn mcp_args_need_stdin(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            break;
        }
        if matches!(arg, "--stdin" | "-" | "--json=-") {
            return true;
        }
        if arg == "--json" && args.get(i + 1).map(String::as_str) == Some("-") {
            return true;
        }
        i += 1;
    }
    false
}

impl<SE: brush_core::ShellExtensions> Builtin<SE> for McpToolBuiltin {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: ExecutionContext<'_, SE>,
    ) -> std::result::Result<ExecutionResult, Self::Error> {
        let name = context.command_name.clone();
        let stdin_payload = if mcp_args_need_stdin(&self.args) {
            let mut buf = Vec::new();
            let read_res = context
                .stdin()
                .take(CAPTURE_LIMIT as u64)
                .read_to_end(&mut buf)
                .map(|_| String::from_utf8_lossy(&buf).into_owned())
                .map_err(|e| anyhow!("failed to read stdin: {e}"));
            Some(read_res)
        } else {
            None
        };
        let (stdout, stderr, code) = super::brush_mcp::execute_mcp_builtin(&name, &self.args, move || {
            stdin_payload.unwrap_or_else(|| Ok(String::new()))
        })
        .await;
        if !stdout.is_empty() {
            let _ = context.stdout().write_all(stdout.as_bytes());
        }
        if !stderr.is_empty() {
            let _ = context.stderr().write_all(stderr.as_bytes());
        }
        Ok(ExecutionResult::new(code.clamp(0, 255) as u8))
    }
}

/// In-process `brush` builtin for `dc-repos` and for the session todo list
/// (`dc-todo-read`, `dc-todo-write`), which uses the store of `TodoRead`/`TodoWrite`.
struct DcHostBuiltin {
    args: Vec<String>,
}

impl ParseArgs for DcHostBuiltin {
    fn content(
        name: &str,
        _content_type: ContentType,
        _options: &ContentOptions,
    ) -> std::result::Result<String, brush_core::Error> {
        Ok(match name {
            super::repositories::COMMAND => super::repositories::USAGE,
            super::brush_todo::READ_COMMAND => super::brush_todo::READ_USAGE,
            _ => super::brush_todo::WRITE_USAGE,
        }
        .to_owned())
    }

    fn parse(invocation: Invocation<'_>) -> std::result::Result<Self, UsageError> {
        Ok(Self {
            args: invocation.args().iter().map(ToString::to_string).collect(),
        })
    }
}

impl<SE: brush_core::ShellExtensions> Builtin<SE> for DcHostBuiltin {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: ExecutionContext<'_, SE>,
    ) -> std::result::Result<ExecutionResult, Self::Error> {
        let name = context.command_name.clone();
        if name == super::repositories::COMMAND {
            let (stdout, stderr, code) = super::repositories::run(&self.args);
            let _ = context.stdout().write_all(stdout.as_bytes());
            let _ = context.stderr().write_all(stderr.as_bytes());
            return Ok(ExecutionResult::new(code as u8));
        }
        let (stdout, stderr, code) = super::brush_todo::run(&name, &self.args, || {
            let mut buf = Vec::new();
            context
                .stdin()
                .take(CAPTURE_LIMIT as u64)
                .read_to_end(&mut buf)
                .map(|_| String::from_utf8_lossy(&buf).into_owned())
                .map_err(|e| anyhow!("failed to read stdin: {e}"))
        });
        if !stdout.is_empty() {
            let _ = context.stdout().write_all(stdout.as_bytes());
        }
        if !stderr.is_empty() {
            let _ = context.stderr().write_all(stderr.as_bytes());
        }
        Ok(ExecutionResult::new(code.clamp(0, 255) as u8))
    }
}

fn mcp_command_names_for_shell(
    existing: &std::collections::HashMap<String, Registration<BrushExtensions>>,
    bundled: &[String],
) -> Vec<String> {
    let Some(ctx) = super::brush_mcp::current() else {
        return Vec::new();
    };
    ctx.command_names()
        .into_iter()
        .filter(|name| {
            !existing.contains_key(name)
                && !bundled.iter().any(|b| b == name)
                && !DC_TOOL_BUILTINS.contains(&name.as_str())
                && name != vault_builtin::NAME
                && name != super::brush_rg::COMMAND
                && name != super::repositories::COMMAND
                && !super::brush_todo::COMMANDS.contains(&name.as_str())
        })
        .collect()
}

pub const CAPTURE_LIMIT: usize = 1024 * 1024;
const CAPTURE_MARKER: &[u8] = b"\n... (capture truncated; middle omitted) ...\n";

fn read_bounded(
    mut reader: impl Read,
    log_path: Option<PathBuf>,
    spill: super::bash_spill::Writer,
) -> (Vec<u8>, bool) {
    let mut log_file = log_path.and_then(|p| std::fs::File::create(p).ok());
    let mut head = Vec::new();
    let mut tail = std::collections::VecDeque::new();
    let mut total = 0usize;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let slice = &buf[..n];
                spill.push(slice);
                let keep = n.min(CAPTURE_LIMIT.saturating_sub(total));
                total += n;
                if let Some(file) = log_file.as_mut() {
                    if keep > 0 {
                        let _ = file.write_all(&slice[..keep]);
                    }
                }
                let head_take = n.min((CAPTURE_LIMIT / 2).saturating_sub(head.len()));
                head.extend_from_slice(&slice[..head_take]);
                let tail_cap = CAPTURE_LIMIT - CAPTURE_LIMIT / 2;
                let rest = &slice[head_take.max(n.saturating_sub(tail_cap))..];
                let drop_n = (tail.len() + rest.len()).saturating_sub(tail_cap);
                tail.drain(..drop_n.min(tail.len()));
                tail.extend(rest.iter().copied());
            }
            Err(_) => break,
        }
    }
    let overflowed = total > CAPTURE_LIMIT;
    let mut out = head;
    if overflowed {
        out.extend_from_slice(CAPTURE_MARKER);
    }
    out.extend(tail);
    (out, overflowed)
}

fn format_stream(bytes: &[u8], overflowed: bool) -> (String, bool) {
    let text = super::utf8::decode_output(bytes);
    let (preview, kept) = crate::performance::preview_with_ranges(&text, super::max_output_bytes());
    let truncated = overflowed || text.len() > kept.kept();
    (preview, truncated)
}

/// Execute a Bash command in-process using `brush-core` with a dedicated Job Object.
pub async fn execute(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    env_script: Option<&str>,
) -> Result<BrushOutput> {
    execute_logged(command, cwd, timeout, env_script, None).await
}

/// Like [`execute`], and also writes the first [`CAPTURE_LIMIT`] bytes of stdout
/// and stderr to `logs` while the command runs.
pub async fn execute_logged(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    env_script: Option<&str>,
    logs: Option<(PathBuf, PathBuf)>,
) -> Result<BrushOutput> {
    let command = command.to_owned();
    let cwd = cwd.to_path_buf();
    let env_script = env_script.map(str::to_owned);
    let job = BrushJob::new();
    let writers = super::bash_spill::writers();
    let (run, abort) = futures::future::abortable(super::path_scope::carry_future({
        let job = job.clone();
        async move {
            execute_inner(
                &command,
                &cwd,
                Some(timeout),
                env_script.as_deref(),
                logs,
                None,
                job,
                writers,
            )
            .await
        }
    }));
    // The script runs on its own thread, which does not see this task's owner.
    let task = script_thread::run(super::background_shell::scope(
        super::background_shell::owner(),
        run,
    ));
    // The thread outlives its receiver, so a cancelled caller (an aborted turn)
    // would leave the script running. Stop it and its children instead.
    let mut guard = StopBrushOnDrop {
        task: Some(abort),
        job,
    };
    // A builtin blocked in the system (opening a FIFO nobody writes to) cannot be
    // interrupted. Give up on its thread rather than never returning.
    let result = match tokio::time::timeout(timeout + STUCK_GRACE, task).await {
        Ok(result) => result.map_err(|_| anyhow!("brush stopped unexpectedly"))?,
        Err(_) => {
            return Err(anyhow!(
                "Command timed out after {}ms and did not stop. Its output was lost.",
                timeout.as_millis()
            ))
        }
    };
    guard.task = None;
    result.map_err(|_| anyhow!("brush job stopped"))?
}

/// How long a stopped or timed-out script may take to collect its output and end.
const STUCK_GRACE: Duration = Duration::from_secs(5);

/// Aborts an in-process `brush` run and kills the processes it started when
/// the caller is dropped before the run finishes.
struct StopBrushOnDrop {
    task: Option<futures::future::AbortHandle>,
    job: Option<Arc<BrushJob>>,
}

impl Drop for StopBrushOnDrop {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            if let Some(job) = &self.job {
                job.terminate();
            }
        }
    }
}

/// Handle to an in-process background `brush` OS thread and its dedicated Job Object.
pub(crate) struct BackgroundBrush {
    pub(crate) job: Option<Arc<BrushJob>>,
    pub(crate) rx: tokio::sync::oneshot::Receiver<Result<BrushOutput>>,
}

impl BackgroundBrush {
    /// Terminate every external child process spawned by this background `brush` thread.
    pub(crate) fn terminate(&self) {
        if let Some(job) = &self.job {
            job.terminate();
        }
    }
}

async fn build_brush_shell(
    cwd: PathBuf,
    mode: LaunchMode,
    pipefail: bool,
) -> Result<Shell<BrushExtensions>> {
    let standalone = matches!(mode, LaunchMode::Standalone);
    let embedded = matches!(mode, LaunchMode::Embedded(_));
    if embedded {
        // The other modes are processes of their own, without databases to protect.
        brush_core::set_open_guard(|path| {
            super::live_sqlite::in_use(path).then_some(super::live_sqlite::REASON)
        });
    }
    let job = match &mode {
        LaunchMode::Embedded(job) => job.clone(),
        _ => None,
    };
    let mut builder = Shell::builder_with_extensions::<BrushExtensions>()
        .task_spawner(CarryTaskSpawner { job })
        .owns_process(standalone)
        .shell_name("brush".to_string())
        .process_launcher(JobProcessLauncher {
            mode,
            vault_failure: Arc::default(),
        })
        .profile(ProfileLoadBehavior::Skip)
        .rc(RcLoadBehavior::Skip)
        .working_dir(cwd)
        .default_builtins(brush_builtins::BuiltinSet::BashMode);
    if pipefail {
        builder = builder.enable_option("pipefail");
    }
    let existing = brush_builtins::default_builtins::<BrushExtensions>(
        brush_builtins::BuiltinSet::BashMode,
    );
    builder = builder.builtin(
        vault_builtin::NAME,
        Registration::of::<vault_builtin::DcVault>(),
    );
    builder = builder
        .builtin("wait", Registration::of::<process_builtins::Wait>())
        .builtin("kill", Registration::of::<process_builtins::Kill>());
    if !standalone {
        builder = builder.builtin(
            "exec",
            Registration::of::<managed_exec::ManagedExec>().special(),
        );
    }
    let bundled = if standalone
        || crate::subprocess::off()
        || BUNDLED_COREUTILS_ENABLED.load(Ordering::Acquire)
    {
        let mut names = bundled_utility_names();
        if crate::subprocess::off() {
            names.extend(super::shell_commands::alone().map(str::to_owned));
            names.sort();
            names.dedup();
        }
        for name in &names {
            if !existing.contains_key(name) {
                builder = builder.builtin(name.clone(), Registration::of::<BundledCoreutil>());
            }
        }
        names
    } else {
        Vec::new()
    };
    for name in DC_TOOL_BUILTINS {
        builder = builder.builtin(name, Registration::of::<DcToolBuiltin>());
    }
    builder = builder.builtin(super::brush_rg::COMMAND, Registration::of::<RgBuiltin>());
    builder = builder.builtin(super::repositories::COMMAND, Registration::of::<DcHostBuiltin>());
    // Only a shell running for a session has a todo list to read or replace.
    if super::brush_todo::current().is_some() {
        for name in super::brush_todo::COMMANDS {
            builder = builder.builtin(name, Registration::of::<DcHostBuiltin>());
        }
    }
    for name in mcp_command_names_for_shell(&existing, &bundled) {
        builder = builder.builtin(name, Registration::of::<McpToolBuiltin>());
    }
    #[cfg(unix)]
    for command in super::host_commands::all() {
        builder = builder.builtin(
            command.name,
            Registration::of::<super::host_commands::HostBuiltin>(),
        );
    }
    let mut shell = builder
        .build()
        .await
        .map_err(|e| anyhow!("Failed to initialize brush shell: {e}"))?;
    if !standalone {
        // Brush imports the host environment in-process; external shells are
        // already scrubbed on their Command before spawn.
        for key in crate::services::background_sessions::INTERNAL_ENV {
            shell.env_mut().unset(key)?;
        }
    }
    for key in [
        super::brush_mcp::BRUSH_MCP_ADDR_ENV,
        super::brush_mcp::BRUSH_MCP_TOKEN_ENV,
        super::shell_files::ENV,
        super::brush_todo::ROOT_ENV,
        super::brush_todo::SESSION_ENV,
        super::brush_todo::RECEIPT_ENV,
        "DEEPSEEK_CODE_WORKER_TOKEN",
        "DEEPSEEK_CODE_WORKER_URL",
        "DEEPSEEK_CODE_BRIDGE_TOKEN",
    ] {
        let _ = shell.env_mut().unset(key);
    }
    if !standalone {
        // `timeout`, `xargs` and other programs look commands up in PATH, where the
        // built-in ones are not. A shell in its own process gets these from its host.
        if let Some(dir) = crate::runtime::resolve_default_data_dir()
            .ok()
            .and_then(|data_dir| ensure_non_brush_tool_shims(&data_dir))
        {
            for (name, value) in tool_shim_env(vec![dir]) {
                let mut variable = brush_core::ShellVariable::new(value.to_string_lossy().into_owned());
                variable.export();
                shell.env_mut().set_global(name, variable)?;
            }
        }
    }
    if embedded {
        // A nested dcl must not inherit its parent's ID. A separate Brush
        // process, on the other hand, receives its ID from the command builder.
        shell.env_mut().unset(super::background_shell::SESSION_ID_ENV)?;
    }
    if let Some((_root, session)) = super::background_shell::owner() {
        let mut exports = Vec::new();
        if !session.is_empty() {
            exports.push((super::background_shell::SESSION_ID_ENV, session));
        }
        for (name, value) in exports {
            let mut variable = brush_core::ShellVariable::new(value);
            variable.export();
            shell.env_mut().set_global(name, variable)?;
        }
    }
    Ok(shell)
}

/// Spawn a dedicated internal OS thread running `brush-core` with its own Job Object,
/// teeing stdout/stderr live into `logs`.
pub(crate) fn spawn_background_thread(
    command: String,
    cwd: PathBuf,
    timeout: Option<Duration>,
    env_script: Option<String>,
    logs: (PathBuf, PathBuf),
    stdin_file: Option<std::fs::File>,
) -> Result<BackgroundBrush> {
    let job = BrushJob::new();
    let script_job = job.clone();
    let mcp_ctx = super::brush_mcp::current();
    let todo_ctx = super::brush_todo::task_context();
    let permissions = super::path_scope::permission_manager();
    let allowed_roots = super::path_scope::allowed_roots();
    let writers = super::bash_spill::writers();
    let run = super::vault::carry(async move {
        execute_inner(
            &command,
            &cwd,
            timeout,
            env_script.as_deref(),
            Some(logs),
            stdin_file,
            script_job,
            writers,
        )
        .await
    });
    let run = super::background_shell::scope(super::background_shell::owner(), run);
    let run = super::shell_files::carry(run);
    let rx = script_thread::run(super::path_scope::scope(
        allowed_roots,
        super::path_scope::with_permissions(
            permissions,
            super::brush_mcp::scope(mcp_ctx, super::brush_todo::scope(todo_ctx, run)),
        ),
    ));
    Ok(BackgroundBrush { job, rx })
}

/// Handle to an in-process `Monitor` `brush` OS thread with streaming pipes
/// and a dedicated Job Object.
pub(crate) struct MonitorBrush {
    pub(crate) job: Option<Arc<BrushJob>>,
    pub(crate) stdout: std::io::PipeReader,
    pub(crate) stderr: std::io::PipeReader,
    pub(crate) exit_rx: tokio::sync::oneshot::Receiver<i32>,
    /// Ends the script itself: killing its processes alone leaves a shell
    /// loop such as `while true; do sleep 1; done` running in the thread.
    /// Dropping it cancels too.
    pub(crate) cancel: tokio::sync::oneshot::Sender<()>,
}

/// Spawn a dedicated internal OS thread running `brush-core` with its own Job Object,
/// returning live `stdout`/`stderr` pipes for `Monitor` line-by-line streaming.
pub(crate) fn spawn_monitor_thread(
    command: String,
    cwd: PathBuf,
    env_script: Option<String>,
) -> Result<MonitorBrush> {
    let (stdout_reader, stdout_writer) =
        std::io::pipe().map_err(|e| anyhow!("Cannot create brush monitor stdout pipe: {e}"))?;
    let (stderr_reader, stderr_writer) =
        std::io::pipe().map_err(|e| anyhow!("Cannot create brush monitor stderr pipe: {e}"))?;
    let stdin_open =
        openfiles::null().map_err(|e| anyhow!("Cannot open null stdin for brush monitor: {e}"))?;
    let job = BrushJob::new();
    let job_for_thread = job.clone();
    let mcp_ctx = super::brush_mcp::current();
    let todo_ctx = super::brush_todo::task_context();
    let permissions = super::path_scope::permission_manager();
    let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
    let script = match env_script {
        Some(env_script) => format!(
            "{{\n{env_script}\n}} && eval '{}'",
            command.replace('\'', "'\"'\"'")
        ),
        None => command,
    };

    let run = async move {
        let job_for_script = job_for_thread.clone();
        let launcher = LaunchMode::Embedded(job_for_thread);
        let mut shell = match build_brush_shell(cwd, launcher, true).await {
            Ok(s) => s,
            Err(err) => {
                let mut w = stderr_writer;
                let _ = writeln!(w, "Failed to initialize brush monitor: {err}");
                return 1;
            }
        };
        let files: Vec<(ShellFd, OpenFile)> = vec![
            (OpenFiles::STDIN_FD, stdin_open),
            (OpenFiles::STDOUT_FD, OpenFile::from(stdout_writer)),
            (OpenFiles::STDERR_FD, OpenFile::from(stderr_writer)),
        ];
        shell.open_files_mut().update_from(files.into_iter());
        if let Some(job) = &job_for_script {
            job.watch_script(shell.process());
        }
        let result = tokio::select! {
            result = shell.run_dash_c_command(script) => result,
            // 128 + SIGTERM, as a stopped external shell reports.
            _ = cancelled => return 143,
        };
        match result {
            Ok(_) if job_for_script.as_ref().is_some_and(|job| *job.stopped.borrow()) => 143,
            Ok(res) => vault_builtin::exit_code(&shell, res),
            Err(err) => {
                if let Some(mut err_out) = shell.open_files().try_stderr().cloned() {
                    let _ = writeln!(err_out, "brush monitor error: {err}");
                }
                1
            }
        }
    };
    let run = super::background_shell::scope(super::background_shell::owner(), run);
    let exit_rx = script_thread::run(super::path_scope::with_permissions(
        permissions,
        super::brush_mcp::scope(mcp_ctx, super::brush_todo::scope(todo_ctx, run)),
    ));

    Ok(MonitorBrush {
        job,
        stdout: stdout_reader,
        stderr: stderr_reader,
        exit_rx,
        cancel,
    })
}

async fn execute_inner(
    command: &str,
    cwd: &Path,
    timeout: Option<Duration>,
    env_script: Option<&str>,
    logs: Option<(PathBuf, PathBuf)>,
    stdin_file: Option<std::fs::File>,
    job: Option<Arc<BrushJob>>,
    [out_spill, err_spill]: [super::bash_spill::Writer; 2],
) -> Result<BrushOutput> {
    let started = Instant::now();
    let script = match env_script {
        Some(env_script) => format!(
            "{{\n{env_script}\n}} && eval '{}'",
            command.replace('\'', "'\"'\"'")
        ),
        None => command.to_owned(),
    };

    let (stdout_reader, stdout_writer) =
        std::io::pipe().map_err(|e| anyhow!("Cannot create brush stdout pipe: {e}"))?;
    let (stderr_reader, stderr_writer) =
        std::io::pipe().map_err(|e| anyhow!("Cannot create brush stderr pipe: {e}"))?;
    let stdin_open = match stdin_file {
        Some(file) => OpenFile::from(file),
        None => openfiles::null().map_err(|e| anyhow!("Cannot open null stdin for brush: {e}"))?,
    };

    let (stdout_log, stderr_log) = match logs {
        Some((out, err)) => (Some(out), Some(err)),
        None => (None, None),
    };
    let capture = |reader, log, spill| {
        let vault = super::vault::current();
        tokio::task::spawn_blocking(move || match vault {
            Some(vault) => read_bounded(vault.filter(reader), log, spill),
            None => read_bounded(reader, log, spill),
        })
    };
    let stdout_task = capture(stdout_reader, stdout_log, out_spill);
    let stderr_task = capture(stderr_reader, stderr_log, err_spill);

    let launcher = LaunchMode::Embedded(job.clone());
    let mut shell = build_brush_shell(cwd.to_path_buf(), launcher, true).await?;
    let expired = Arc::new(AtomicBool::new(false));
    let (_collecting, collected) = tokio::sync::oneshot::channel::<()>();
    if let Some(job) = &job {
        job.watch_script(shell.process());
        // A builtin waiting for a pipe blocks this thread and its timer, and a job left
        // in the background can keep the output open after the script has finished.
        if let Some(limit) = timeout {
            let job = job.clone();
            let expired = expired.clone();
            script_thread::watch(async move {
                tokio::select! {
                    _ = collected => {}
                    _ = tokio::time::sleep(limit + Duration::from_millis(200)) => {
                        expired.store(true, Ordering::Release);
                        job.terminate();
                    }
                }
            });
        }
    }

    let files: Vec<(ShellFd, OpenFile)> = vec![
        (OpenFiles::STDIN_FD, stdin_open),
        (OpenFiles::STDOUT_FD, OpenFile::from(stdout_writer)),
        (OpenFiles::STDERR_FD, OpenFile::from(stderr_writer)),
    ];
    shell.open_files_mut().update_from(files.into_iter());

    // Only the script watches for a stop: a timeout stops the job too, and its
    // output must still be collected below.
    let run = async {
        let run = shell.run_dash_c_command(script);
        match &job {
            Some(job) => job.until_stopped(run).await,
            None => Some(run.await),
        }
    };
    let run_result = match timeout {
        Some(limit) => tokio::time::timeout(limit, run).await.ok(),
        None => Some(run.await),
    };
    let run_result = match run_result {
        Some(None) if expired.load(Ordering::Acquire) => None,
        Some(None) => return Err(anyhow!("brush job stopped")),
        Some(finished) => finished,
        None => None,
    };
    // `exit` (or `exec`) ends the shell before an external shell's trailing
    // `pwd` would run, so the caller keeps the directory it started in.
    let exited = matches!(&run_result, Some(Ok(result)) if result.is_exit());
    let working_dir = if exited {
        cwd.to_path_buf()
    } else {
        shell.working_dir().to_path_buf()
    };

    if let Some(note) = exited.then(|| no_match::stopped(&shell, command)).flatten() {
        if let Some(mut stderr) = shell.open_files().try_stderr().cloned() {
            let _ = writeln!(stderr, "{note}");
        }
    }

    let (mut exit_code, mut timed_out) = match run_result {
        Some(Ok(exec_res)) => (vault_builtin::exit_code(&shell, exec_res), false),
        Some(Err(err)) => {
            let mut err_out = shell.open_files().try_stderr().cloned();
            if let Some(ref mut w) = err_out {
                let _ = writeln!(w, "brush error: {err}");
            }
            (1, false)
        }
        None => {
            if let Some(job) = &job {
                job.terminate();
            }
            (124, true)
        }
    };

    let no_failure = (!exited && matches!(exit_code, 1 | 2))
        .then(|| no_match::reason(&shell))
        .flatten();

    // Drop the shell to close write ends of pipes so reader tasks finish cleanly.
    drop(shell);

    let (stdout_bytes, stdout_over) = stdout_task.await.unwrap_or_default();
    let (stderr_bytes, stderr_over) = stderr_task.await.unwrap_or_default();
    if expired.load(Ordering::Acquire) {
        (exit_code, timed_out) = (124, true);
    }
    let (stdout, stdout_truncated) = format_stream(&stdout_bytes, stdout_over);
    let (mut stderr, stderr_truncated) = format_stream(&stderr_bytes, stderr_over);
    if timed_out {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        if let Some(limit) = timeout {
            stderr.push_str(&format!(
                "Command timed out after {}ms",
                limit.as_millis()
            ));
        }
    }

    Ok(BrushOutput {
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        exit_code,
        timed_out,
        working_dir,
        duration_ms: started.elapsed().as_millis() as u64,
        no_failure: no_failure.filter(|_| !timed_out),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shim_from_another_version_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dc-vault");
        std::fs::write(&path, "#!/bin/sh\nexec '/old/dcl' vault \"$@\"\n").unwrap();
        let write = || write_shim(dir.path(), "dc-vault", "/new/dcl", "brush --command dc-vault");
        write().unwrap();
        let current = "#!/bin/sh\nexec '/new/dcl' brush --command dc-vault \"$@\"\n";
        assert_eq!(std::fs::read_to_string(&path).unwrap(), current);
        let saved = path.metadata().unwrap().modified().unwrap();
        write().unwrap();
        assert_eq!(path.metadata().unwrap().modified().unwrap(), saved);
    }

    #[tokio::test]
    async fn brush_core_runs_scripts_pipes_and_tracks_working_dir() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub dir");
        std::fs::create_dir(&sub).unwrap();

        let out = execute(
            "echo \"name=$0\"; x=hello; if [ \"$x\" = hello ]; then echo \"ok:$x\"; fi; cd 'sub dir'; pwd",
            dir.path(),
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap();

        assert_eq!(out.exit_code, 0, "stderr={}", out.stderr);
        assert!(!out.timed_out);
        assert!(out.stdout.contains("name=brush"), "stdout={}", out.stdout);
        assert!(out.stdout.contains("ok:hello"), "stdout={}", out.stdout);
        assert!(
            out.working_dir.ends_with("sub dir"),
            "working_dir={:?}",
            out.working_dir
        );
    }

    #[tokio::test]
    async fn case_patterns_do_not_close_command_substitutions() {
        let dir = tempfile::tempdir().unwrap();
        let out = execute(
            r#"printf 'brush result: %s\n' "$(case abc in abc) echo yes;; esac)"
v=$(case b in
  (a) echo no;;
  b|c) case x in x) echo nested;; esac;;
  *) echo no;;
esac)
echo "$v:$(echo case a in):$(echo 'case a in x)'):$(case a in esac)"
echo "$(case x in x) echo $(case z in z) echo inner;; esac);; esac)""#,
            dir.path(),
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, 0, "{}", out.stderr);
        assert_eq!(
            out.stdout,
            "brush result: yes\nnested:case a in:case a in x):\ninner\n",
            "{}",
            out.stderr
        );
    }

    /// A model copies `V=$(rg -o ...)` from ripgrep habits, where piped output
    /// carries no line numbers. It still wants them when it reads the matches.
    #[tokio::test]
    async fn rg_numbers_lines_only_where_a_reader_sees_them() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.toml"), "name = x\nversion = 12\n").unwrap();
        let out = execute(
            "v=$(rg -o '[0-9]+' a.toml | head -1); echo \"v=$v\"\n\
             echo \"n=$(rg -no '[0-9]+' a.toml)\"\n\
             while read -r l; do echo \"p=$l\"; done < <(rg version a.toml)\n\
             (rg version a.toml)\n\
             rg version a.toml | cat\n\
             cat a.toml | rg version\n\
             rg version < a.toml\n\
             rg -v name a.toml > b.toml; cat b.toml\n\
             { rg name a.toml; } >> b.toml; cat b.toml\n\
             rg -o version a.toml b.toml -I | sort -u\n\
             rg -o version a.toml",
            dir.path(),
            Duration::from_secs(20),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            out.stdout,
            "v=12\nn=2:12\np=version = 12\n2:version = 12\n2:version = 12\nversion = 12\nversion = 12\n\
             version = 12\nversion = 12\nname = x\nversion\n2:version\n",
            "stderr={}",
            out.stderr
        );
    }

    #[tokio::test]
    async fn brush_core_preserves_nonzero_exit_code_and_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let out = execute(
            "echo err_msg >&2; exit 7",
            dir.path(),
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap();

        assert_eq!(out.exit_code, 7);
        assert!(out.stderr.contains("err_msg"), "stderr={}", out.stderr);
    }

    // The shell lives in the host process: a real execve would replace the
    // whole process (dcl, or the test binary) and exit it silently.
    #[tokio::test]
    async fn exec_in_a_script_runs_its_command_and_ends_only_the_shell() {
        let dir = tempfile::tempdir().unwrap();
        let run = |script: &'static str| {
            let cwd = dir.path().to_path_buf();
            async move {
                execute(script, &cwd, Duration::from_secs(10), None)
                    .await
                    .unwrap()
            }
        };
        let out = run("echo before; exec sh -c 'echo inside; exit 3'; echo after").await;
        assert_eq!(out.exit_code, 3);
        assert!(
            out.stdout.contains("before\ninside"),
            "stdout={}",
            out.stdout
        );
        assert!(!out.stdout.contains("after"), "stdout={}", out.stdout);

        let out = run("exec -- echo dashed").await;
        assert_eq!((out.exit_code, out.stdout.trim()), (0, "dashed"));

        let out = run("exec 2>&1; echo redirected >&2; echo kept").await;
        assert!(out.stdout.contains("redirected"), "stdout={}", out.stdout);
        assert!(out.stdout.contains("kept"), "stdout={}", out.stdout);

        let out = run("(exec echo sub); echo parent").await;
        assert!(out.stdout.contains("sub\nparent"), "stdout={}", out.stdout);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn early_brush_stop_skips_builtin_redirection_and_rejects_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let job = BrushJob::new().unwrap();
        let launcher = LaunchMode::Embedded(Some(job.clone()));
        let mut shell = build_brush_shell(dir.path().into(), launcher, true)
            .await
            .unwrap();
        job.stop().unwrap();
        let result = job
            .until_stopped(async {
                shell
                    .run_dash_c_command("printf ran > early".to_owned())
                    .await
            })
            .await;
        assert!(result.is_none());
        assert!(!dir.path().join("early").exists());

        let params = shell.default_exec_params();
        let ctx = ExecutionContext::new(&mut shell, "true".into(), params);
        let request = compose_launch_request(
            &ctx,
            Path::new("/bin/true"),
            "true",
            &[] as &[String],
            ProgramEnvironment::Empty,
        );
        assert!(matches!(ctx.shell.process_launcher().spawn(request),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted));
    }

    /// Scripts that never wait for anything outside the shell.
    const BUSY_SCRIPTS: [&str; 8] = [
        "while true; do :; done",
        "until false; do :; done",
        "for ((;;)); do :; done",
        "while true; do x=$((x+1)); done",
        "f() { while true; do :; done; }; f",
        "while true; do echo x; done | while read -r line; do :; done",
        "while true; do :; done | cat",
        "x=$(while true; do :; done)",
    ];

    // Both run on their own thread, so a script that cannot be stopped fails
    // the test instead of hanging it.
    #[tokio::test]
    async fn a_busy_script_stops_when_it_is_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let mut stuck = Vec::new();
        for script in BUSY_SCRIPTS {
            let mon = spawn_monitor_thread(script.into(), dir.path().into(), None).unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            mon.cancel.send(()).expect(script);
            mon.job.unwrap().terminate();
            match tokio::time::timeout(Duration::from_secs(5), mon.exit_rx).await {
                Ok(code) => assert_eq!(code.unwrap(), 143, "{script}"),
                Err(_) => stuck.push(script),
            }
        }
        assert!(stuck.is_empty(), "still running: {stuck:#?}");
    }

    #[tokio::test]
    async fn a_busy_script_stops_at_its_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let mut stuck = Vec::new();
        for (n, script) in BUSY_SCRIPTS.into_iter().enumerate() {
            let logs = (
                dir.path().join(format!("{n}.out")),
                dir.path().join(format!("{n}.err")),
            );
            let limit = Some(Duration::from_millis(300));
            let bg =
                spawn_background_thread(script.into(), dir.path().into(), limit, None, logs, None)
                    .unwrap();
            match tokio::time::timeout(Duration::from_secs(5), bg.rx).await {
                Ok(out) => assert!(out.unwrap().unwrap().timed_out, "{script}"),
                Err(_) => stuck.push(script),
            }
        }
        assert!(stuck.is_empty(), "still running: {stuck:#?}");
    }

    /// Prints the cost of shell loops; run by hand before and after a change.
    #[tokio::test]
    #[ignore = "timing only"]
    async fn shell_loop_speed() {
        let dir = tempfile::tempdir().unwrap();
        for _ in 0..5 {
            let script = "i=0; while ((i < 200000)); do ((i++)); done; echo $i";
            let out = execute(script, dir.path(), Duration::from_secs(120), None)
                .await
                .unwrap();
            assert_eq!(out.stdout.trim(), "200000");
            println!("200000 iterations: {} ms", out.duration_ms);
        }
    }

    #[tokio::test]
    async fn brush_background_thread_writes_logs_and_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let out_log = dir.path().join("stdout.log");
        let err_log = dir.path().join("stderr.log");
        let bg = spawn_background_thread(
            "echo bg_hello; echo bg_err >&2".into(),
            dir.path().to_path_buf(),
            Some(Duration::from_secs(10)),
            None,
            (out_log.clone(), err_log.clone()),
            None,
        )
        .unwrap();
        let out = bg.rx.await.unwrap().unwrap();
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.contains("bg_hello"));
        assert!(out.stderr.contains("bg_err"));
        assert!(std::fs::read_to_string(&out_log).unwrap().contains("bg_hello"));
        assert!(std::fs::read_to_string(&err_log).unwrap().contains("bg_err"));
    }

    #[tokio::test]
    async fn brush_dc_builtins_chain_glob_rg_and_read_with_live_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("pkg");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("alpha.rs"), "fn alpha() {}\nlet marker = 42;\n").unwrap();
        std::fs::write(sub.join("beta.txt"), "hello world\n").unwrap();

        let script = r#"
cd pkg
dc-glob "*.rs"
echo "---"
rg -i "MARKER" --glob "*.rs"
echo "---"
dc-read alpha.rs --offset 2 --limit 1
"#;
        let out = execute(script, dir.path(), Duration::from_secs(10), None)
            .await
            .unwrap();
        assert_eq!(out.exit_code, 0, "stderr={}", out.stderr);
        assert!(out.stdout.contains("alpha.rs"), "stdout={}", out.stdout);
        assert!(out.stdout.contains("let marker = 42;"), "stdout={}", out.stdout);
        assert!(out.stdout.contains("2\tlet marker = 42;"), "stdout={}", out.stdout);

        // No match exits 1 (standard ripgrep convention for `&&` / `||` chaining).
        let miss = execute(
            "rg 'NEVER_MATCHES_12345' pkg",
            dir.path(),
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap();
        assert_eq!(miss.exit_code, 1, "stdout={} stderr={}", miss.stdout, miss.stderr);

        // Standard rg options and stdin piping.
        std::fs::write(sub.join("gamma.ts"), "notice\na||b\n").unwrap();
        for (command, expected) in [
            (r#"rg -n "marker|notice" pkg --glob "*.rs" --glob "*.ts""#, &["marker", "notice"][..]),
            (r#"rg "hello" . -g "*.txt" -l"#, &["beta.txt"]),
            (r#"rg -C1 "mark(er|et)" pkg"#, &["fn alpha", "marker"]),
            (r#"rg -F "a||b" pkg"#, &["a||b"]),
            (r#"rg -e hello -e notice pkg"#, &["hello", "notice"]),
            (r#"rg -v "alpha" pkg/alpha.rs"#, &["let marker = 42;"]),
            (r#"printf "line1\nfind-me\n" | rg "find-me""#, &["find-me"]),
            (r#"printf "line1\nfind-me\n" | rg -n "find-me""#, &["2:find-me"]),
        ] {
            let out = execute(command, dir.path(), Duration::from_secs(10), None).await.unwrap();
            assert_eq!(out.exit_code, 0, "{command}: {}", out.stderr);
            for text in expected {
                assert!(out.stdout.contains(text), "{command}: {}", out.stdout);
            }
        }
        for command in [
            r#"rg -w "mark" pkg"#,
            r#"rg "hello" . -g "!pkg/**""#,
        ] {
            let out = execute(command, dir.path(), Duration::from_secs(10), None).await.unwrap();
            assert_eq!((out.exit_code, out.stdout.as_str()), (1, ""), "{command}: {}", out.stderr);
        }

        // Multiple positional paths (file + directory) are supported.
        let other = dir.path().join("vite.config.ts");
        std::fs::write(&other, "export default { marker: 'from-vite' };\n").unwrap();
        let multi = execute(
            "rg -i 'marker' vite.config.ts pkg",
            dir.path(),
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap();
        assert_eq!(multi.exit_code, 0, "stderr={}", multi.stderr);
        assert!(multi.stdout.contains("from-vite"), "stdout={}", multi.stdout);
        assert!(multi.stdout.contains("let marker = 42;"), "stdout={}", multi.stdout);

        let multi_miss = execute(
            "rg 'NEVER_MATCHES_12345' vite.config.ts pkg",
            dir.path(),
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            multi_miss.exit_code, 1,
            "stdout={} stderr={}",
            multi_miss.stdout, multi_miss.stderr
        );

        // `dc-grep` is no longer a registered builtin.
        let removed = execute("type -t dc-grep", dir.path(), Duration::from_secs(10), None)
            .await
            .unwrap();
        assert_ne!(removed.stdout.trim(), "builtin");
    }

    #[tokio::test]
    async fn brush_mcp_builtins_chain_multiple_mcp_calls_and_enforce_permissions() {
        use crate::mcp::sdk::{Host as SdkHost, Runtime as SdkRuntime};
        use crate::mcp::{McpServerManager, McpToolRegistry};
        use crate::permissions::{AuditLogger, PermissionManager, PermissionMode};
        use crate::tools::{brush_mcp, path_scope};
        use serde_json::{json, Value};
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Mutex;

        #[derive(Default)]
        struct MobileMcpFixture {
            recorded: Mutex<Vec<(String, Value)>>,
        }

        impl SdkHost for MobileMcpFixture {
            fn exchange<'a>(
                &'a self,
                _server: &'a str,
                message: Value,
            ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>> {
                Box::pin(async move {
                    let method = message["method"].as_str().unwrap_or_default();
                    let result = match method {
                        "initialize" => json!({
                            "protocolVersion": "2024-11-05",
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "mobile-mcp", "version": "1.0.0" }
                        }),
                        "notifications/initialized" => return Ok(Value::Null),
                        "tools/list" => json!({
                            "tools": [
                                {
                                    "name": "mobile_list_available_devices",
                                    "description": "List available mobile devices.",
                                    "inputSchema": { "type": "object", "properties": {} },
                                    "annotations": { "readOnlyHint": true }
                                },
                                {
                                    "name": "mobile_click_on_screen_at_coordinates",
                                    "description": "Click screen coordinates on a device.",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": {
                                            "device_id": { "type": "string" },
                                            "x": { "type": "integer" },
                                            "y": { "type": "integer" }
                                        },
                                        "required": ["device_id", "x", "y"]
                                    },
                                    "annotations": { "readOnlyHint": false }
                                },
                                {
                                    "name": "mobile_take_screenshot",
                                    "description": "Take a screenshot of the device.",
                                    "inputSchema": { "type": "object", "properties": {} },
                                    "annotations": { "readOnlyHint": true }
                                }
                            ]
                        }),
                        "tools/call" => {
                            let tool_name = message["params"]["name"]
                                .as_str()
                                .unwrap_or_default()
                                .to_owned();
                            let args = message["params"]["arguments"].clone();
                            self.recorded
                                .lock()
                                .unwrap()
                                .push((tool_name.clone(), args.clone()));
                            match tool_name.as_str() {
                                "mobile_list_available_devices" => json!({
                                    "content": [{ "type": "text", "text": "emulator-5554" }]
                                }),
                                "mobile_click_on_screen_at_coordinates" => {
                                    if args["x"].as_i64() == Some(-1) {
                                        json!({
                                            "isError": true,
                                            "content": [{ "type": "text", "text": "invalid coordinate" }]
                                        })
                                    } else {
                                        json!({
                                            "content": [{
                                                "type": "text",
                                                "text": format!(
                                                    "clicked {}:({},{})",
                                                    args["device_id"].as_str().unwrap_or_default(),
                                                    args["x"],
                                                    args["y"]
                                                )
                                            }]
                                        })
                                    }
                                }
                                "mobile_take_screenshot" => {
                                    use base64::Engine as _;
                                    let b64 = base64::engine::general_purpose::STANDARD
                                        .encode(b"\x89PNG\r\n\x1a\nfake");
                                    json!({
                                        "content": [{
                                            "type": "image",
                                            "mimeType": "image/png",
                                            "data": b64
                                        }]
                                    })
                                }
                                other => anyhow::bail!("unexpected tool: {other}"),
                            }
                        }
                        other => anyhow::bail!("unexpected method: {other}"),
                    };
                    Ok(json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }))
                })
            }

            fn close(&self) {}
        }

        let dir = tempfile::tempdir().unwrap();
        let fixture = Arc::new(MobileMcpFixture::default());
        let sdk = Arc::new(SdkRuntime::default());
        sdk.install(vec!["mobile-mcp".to_owned()], fixture.clone())
            .unwrap();
        let manager = Arc::new(McpServerManager::new(dir.path().to_path_buf()));
        let registry = Arc::new(McpToolRegistry::new(manager).with_sdk(sdk));
        let tools = registry.get_all_tools().await.unwrap();
        let mcp_ctx = brush_mcp::BrushMcpContext::from_tools(
            registry.clone(),
            tools,
            Some("conv-test".to_owned()),
            dir.path().to_path_buf(),
        )
        .expect("mcp tools should be present");

        // 1. Chain multiple MCP calls serially with variables, typed flags, --stdin, --help, and image output.
        let script = r#"
dev=$(mobile-mcp__mobile_list_available_devices)
mobile-mcp__mobile_click_on_screen_at_coordinates --device-id "$dev" --x 120 --y 340
echo '{"device_id":"emulator-5554","x":50,"y":60}' | mobile-mcp__mobile_click_on_screen_at_coordinates --stdin
mobile-mcp__mobile_click_on_screen_at_coordinates --help | head -n 1
mobile-mcp__mobile_take_screenshot
"#;
        let out = brush_mcp::scope(
            Some(mcp_ctx.clone()),
            execute(script, dir.path(), Duration::from_secs(10), None),
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, 0, "stderr={}", out.stderr);
        assert!(
            out.stdout.contains("clicked emulator-5554:(120,340)"),
            "stdout={}",
            out.stdout
        );
        assert!(
            out.stdout.contains("clicked emulator-5554:(50,60)"),
            "stdout={}",
            out.stdout
        );
        assert!(
            out.stdout
                .contains("Usage: mobile-mcp__mobile_click_on_screen_at_coordinates"),
            "stdout={}",
            out.stdout
        );
        assert!(
            out.stdout.contains("image/png") && out.stdout.contains("saved to"),
            "stdout={}",
            out.stdout
        );

        let calls = fixture.recorded.lock().unwrap().clone();
        assert_eq!(calls.len(), 4, "calls={calls:?}");
        assert_eq!(calls[0].0, "mobile_list_available_devices");
        assert_eq!(calls[0].1, json!({}));
        assert_eq!(calls[1].0, "mobile_click_on_screen_at_coordinates");
        assert_eq!(
            calls[1].1,
            json!({"device_id": "emulator-5554", "x": 120, "y": 340})
        );
        assert_eq!(calls[2].0, "mobile_click_on_screen_at_coordinates");
        assert_eq!(
            calls[2].1,
            json!({"device_id": "emulator-5554", "x": 50, "y": 60})
        );

        // 2. MCP isError=true exits 1 and short-circuits `&&`.
        let err_out = brush_mcp::scope(
            Some(mcp_ctx.clone()),
            execute(
                "mobile-mcp__mobile_click_on_screen_at_coordinates --device-id emulator-5554 --x -1 --y 0 && echo SHOULD_NOT_RUN",
                dir.path(),
                Duration::from_secs(10),
                None,
            ),
        )
        .await
        .unwrap();
        assert_eq!(err_out.exit_code, 1);
        assert!(err_out.stderr.contains("invalid coordinate"), "stderr={}", err_out.stderr);
        assert!(!err_out.stdout.contains("SHOULD_NOT_RUN"));

        // 3. PlanMode allows read-only MCP commands and blocks non-read-only MCP commands.
        let pm = Arc::new(PermissionManager::new(Arc::new(AuditLogger::new(16))));
        pm.set_mode(PermissionMode::PlanMode);
        let plan_ok = path_scope::with_permissions(
            Some(pm.clone()),
            brush_mcp::scope(
                Some(mcp_ctx.clone()),
                execute(
                    "mobile-mcp__mobile_list_available_devices",
                    dir.path(),
                    Duration::from_secs(10),
                    None,
                ),
            ),
        )
        .await
        .unwrap();
        assert_eq!(plan_ok.exit_code, 0, "stderr={}", plan_ok.stderr);
        assert!(plan_ok.stdout.contains("emulator-5554"));

        let plan_denied = path_scope::with_permissions(
            Some(pm),
            brush_mcp::scope(
                Some(mcp_ctx.clone()),
                execute(
                    "mobile-mcp__mobile_click_on_screen_at_coordinates --device-id emulator-5554 --x 1 --y 2",
                    dir.path(),
                    Duration::from_secs(10),
                    None,
                ),
            ),
        )
        .await
        .unwrap();
        assert_eq!(plan_denied.exit_code, 126, "stderr={}", plan_denied.stderr);
        assert!(
            plan_denied.stderr.contains("permission denied"),
            "stderr={}",
            plan_denied.stderr
        );

        // 4. Image captured during brush execution is queued on BrushMcpContext for multimodal Bash output.
        let captured = mcp_ctx.take_images();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].mime_type, "image/png");
        assert!(captured[0].path.is_some());

        // 5. Loopback bridge forwards list/call, enforces host permissions, and captures images on the host.
        let bridge = brush_mcp::start_bridge(Some(mcp_ctx.clone()), None).await.unwrap();
        let bridged_ctx = brush_mcp::connect_bridge(&bridge.addr, &bridge.token)
            .await
            .unwrap()
            .expect("bridged context should list tools");
        let bridged_out = brush_mcp::scope(
            Some(bridged_ctx),
            execute(
                "mobile-mcp__mobile_list_available_devices && mobile-mcp__mobile_take_screenshot",
                dir.path(),
                Duration::from_secs(10),
                None,
            ),
        )
        .await
        .unwrap();
        assert_eq!(bridged_out.exit_code, 0, "stderr={}", bridged_out.stderr);
        assert!(bridged_out.stdout.contains("emulator-5554"));
        assert!(bridged_out.stdout.contains("attached to this Bash result"));
        let host_captured = mcp_ctx.take_images();
        assert_eq!(host_captured.len(), 1);
        assert_eq!(host_captured[0].mime_type, "image/png");
        drop(bridge);

        // 6. Persistent daemon clients (`adb` / `adb.exe`) are exempted from kill-on-close BrushJob.
        assert!(is_persistent_daemon_client(Path::new("adb")));
        assert!(is_persistent_daemon_client(Path::new(r"D:\Android\sdk\platform-tools\adb.exe")));
        assert!(!is_persistent_daemon_client(Path::new("python.exe")));
    }

    #[tokio::test]
    async fn brush_todo_builtins_write_read_pipe_and_respect_session_scope() {
        use crate::tools::brush_todo::{self, BrushTodoContext};
        let dir = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let ctx = BrushTodoContext::new(root.path().to_path_buf(), session.clone());

        // 1. Chained write + read inside brush shares the same store as TodoRead/TodoWrite.
        let chained = brush_todo::scope(
            Some(ctx.clone()),
            execute(
                "dc-todo-write --completed 'Step 1' --in-progress 'Step 2' --pending 'Step 3' && dc-todo-read",
                dir.path(),
                Duration::from_secs(10),
                None,
            ),
        )
        .await
        .unwrap();
        assert_eq!(chained.exit_code, 0, "stderr={}", chained.stderr);
        assert!(chained.stdout.contains("[x] Step 1\n[>] Step 2\n[ ] Step 3\n"));
        let saved = crate::tools::tasks::read_session_todos(root.path(), &session);
        assert_eq!(saved.len(), 3);
        assert_eq!(saved[1].content, "Step 2");
        assert_eq!(saved[1].status, "in_progress");

        // 2. Piped --stdin JSON works and --json output is valid JSON.
        let piped = brush_todo::scope(
            Some(ctx.clone()),
            execute(
                r#"printf '%s' '[{"content":"Piped","status":"pending"}]' | dc-todo-write --stdin && dc-todo-read --json"#,
                dir.path(),
                Duration::from_secs(10),
                None,
            ),
        )
        .await
        .unwrap();
        assert_eq!(piped.exit_code, 0, "stderr={}", piped.stderr);
        assert!(piped.stdout.contains("[ ] Piped"));
        assert!(piped.stdout.contains(r#""content":"Piped""#));

        // 3. Without a BrushTodoContext, the builtins are not registered.
        let no_scope = brush_todo::scope(
            None,
            execute(
                "dc-todo-read",
                dir.path(),
                Duration::from_secs(10),
                None,
            ),
        )
        .await
        .unwrap();
        assert_ne!(no_scope.exit_code, 0);
    }
}
