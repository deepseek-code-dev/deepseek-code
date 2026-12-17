//! Identities for the shells that run inside one process.
//!
//! Bash forks for each subshell, so `$$`, `$!` and `$BASHPID` name processes that
//! `kill` and `wait` act on. Here every shell runs in the host's process, so each
//! one gets a [`ScriptProcess`] instead: an ID that belongs to no real process,
//! and the signals sent to it. Signalling it can only ever end that script.

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::sync::watch;

use crate::{ExecutionResult, error, sys::process::ProcessId};

/// Larger than any process ID Linux, macOS or (in practice) Windows hands out.
const FIRST_ID: ProcessId = 1_500_000_000;

/// The number of the signal that can't be trapped.
pub const SIGKILL: i32 = 9;

static NEXT_ID: AtomicI32 = AtomicI32::new(FIRST_ID);
static LIVE: LazyLock<Mutex<HashMap<ProcessId, Weak<ScriptProcess>>>> =
    LazyLock::new(Mutex::default);

thread_local! {
    /// The shell this thread runs. Reads from pipes end with it.
    static CURRENT: RefCell<Weak<ScriptProcess>> = const { RefCell::new(Weak::new()) };
}

/// Waits until a pipe has something to read (or has ended), so that a builtin
/// blocked on it doesn't outlive its shell.
///
/// # Arguments
///
/// * `is_ready` - Waits for the pipe for up to the given time.
pub(crate) fn wait_to_read(
    mut is_ready: impl FnMut(Duration) -> std::io::Result<bool>,
) -> std::io::Result<()> {
    let Some(shell) = CURRENT.with_borrow(Weak::upgrade) else {
        return Ok(());
    };
    // Many shells may be waiting at once, so one that has waited for long looks less often.
    let mut interval = Duration::from_millis(10);
    while !is_ready(interval)? {
        if shell.is_ended() {
            return Err(std::io::Error::other("the shell was stopped"));
        }
        interval = (interval * 2).min(Duration::from_millis(200));
    }
    Ok(())
}

/// What `$!` names for a background job.
#[derive(Clone, Copy, Default)]
enum Leader {
    /// The job may still start a program of its own.
    Pending,
    /// The job is a single program, with this process ID.
    Program(ProcessId),
    /// The job is a subshell.
    #[default]
    Shell,
}

#[derive(Default)]
struct State {
    /// Signals with a handler (`false`) or ignored (`true`).
    trapped: HashMap<i32, bool>,
    /// Trapped signals whose handlers haven't run yet.
    pending: Vec<i32>,
    /// The signal that ended the shell.
    fatal: Option<i32>,
    finished: bool,
    programs: Vec<ProcessId>,
    children: Vec<Weak<ScriptProcess>>,
    leader: Leader,
}

/// A shell's identity; see the module's documentation.
pub struct ScriptProcess {
    id: ProcessId,
    state: Mutex<State>,
    /// Set while there is a signal to act on, so checking costs one load.
    attention: AtomicBool,
    changed: watch::Sender<()>,
    live: Arc<AtomicUsize>,
}

impl ScriptProcess {
    /// Returns the identity of a script that isn't part of another one.
    ///
    /// # Arguments
    ///
    /// * `id` - Its ID: the real process ID if the shell has the process to itself.
    pub(crate) fn root(id: Option<ProcessId>) -> Arc<Self> {
        Self::new(id, State::default(), Arc::default())
    }

    fn new(id: Option<ProcessId>, state: State, live: Arc<AtomicUsize>) -> Arc<Self> {
        live.fetch_add(1, Ordering::Relaxed);
        let process = Arc::new(Self {
            id: id.unwrap_or_else(|| NEXT_ID.fetch_add(1, Ordering::Relaxed)),
            state: Mutex::new(state),
            attention: AtomicBool::new(false),
            changed: watch::Sender::new(()),
            live,
        });
        lock(&LIVE).insert(process.id, Arc::downgrade(&process));
        process
    }

    /// Returns the identity of a subshell. Only ignored signals are inherited.
    pub(crate) fn child(&self) -> Arc<Self> {
        let mut state = self.state();
        let trapped = state.trapped.iter().filter(|(_, ignored)| **ignored);
        let inherited = State {
            trapped: trapped
                .map(|(signal, ignored)| (*signal, *ignored))
                .collect(),
            ..State::default()
        };
        let child = Self::new(None, inherited, self.live.clone());
        if state.children.len() >= 64 && state.children.len().is_power_of_two() {
            state.children.retain(|child| child.strong_count() > 0);
        }
        state.children.push(Arc::downgrade(&child));
        child
    }

    /// Finds the running shell with the given ID.
    pub fn find(id: ProcessId) -> Option<Arc<Self>> {
        let process = lock(&LIVE).get(&id)?.upgrade()?;
        let finished = process.state().finished;
        (!finished).then_some(process)
    }

    /// Returns the shell's ID.
    pub const fn id(&self) -> ProcessId {
        self.id
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Sends the shell a signal: queues its handler, or ends the shell and the
    /// programs it runs. Signals that would stop or continue a process are ignored.
    pub fn signal(&self, signal: i32) {
        let mut state = self.state();
        match state.trapped.get(&signal) {
            Some(true) if signal != SIGKILL => return,
            Some(false) if signal != SIGKILL => state.pending.push(signal),
            _ if ignored_by_default(signal) => return,
            _ => {
                drop(state);
                self.end(signal);
                return;
            }
        }
        self.attention.store(true, Ordering::Release);
        drop(state);
        self.changed.send_replace(());
    }

    fn end(&self, signal: i32) {
        let mut state = self.state();
        if state.fatal.is_some() || state.finished {
            return;
        }
        state.fatal = Some(signal);
        self.attention.store(true, Ordering::Release);
        let programs = std::mem::take(&mut state.programs);
        let children = std::mem::take(&mut state.children);
        drop(state);
        self.changed.send_replace(());
        for program in programs {
            end_program(program, signal);
        }
        for child in children.iter().filter_map(Weak::upgrade) {
            child.end(signal);
        }
    }

    /// Records how the shell handles a signal: `None` for the default way, or
    /// whether it's ignored rather than handled.
    pub(crate) fn set_trapped(&self, signal: i32, ignored: Option<bool>) {
        let mut state = self.state();
        match ignored {
            Some(ignored) => state.trapped.insert(signal, ignored),
            None => state.trapped.remove(&signal),
        };
    }

    /// Returns whether there is a signal to act on.
    pub(crate) fn needs_attention(&self) -> bool {
        self.attention.load(Ordering::Acquire)
    }

    /// Returns whether a signal ended the shell, for long builtins to stop early.
    pub fn is_ended(&self) -> bool {
        self.ended_by().is_some()
    }

    /// Returns the signal that ended the shell.
    pub(crate) fn ended_by(&self) -> Option<i32> {
        self.needs_attention().then(|| self.state().fatal).flatten()
    }

    /// Returns the signal that ended the shell, or else takes the next one to handle.
    pub(crate) fn take_signal(&self) -> Option<Result<i32, i32>> {
        let mut state = self.state();
        if let Some(signal) = state.fatal {
            return Some(Err(signal));
        }
        let signal = (!state.pending.is_empty()).then(|| state.pending.remove(0));
        self.attention
            .store(!state.pending.is_empty(), Ordering::Release);
        signal.map(Ok)
    }

    /// Forgets the signal that ended the shell, for its `EXIT` handler to run.
    pub(crate) fn revive(&self) {
        let mut state = self.state();
        state.fatal = None;
        state.pending.clear();
        self.attention.store(false, Ordering::Release);
    }

    async fn until<T>(&self, check: impl Fn(&State) -> Option<T>) -> T {
        let mut changed = self.changed.subscribe();
        loop {
            if let Some(value) = check(&self.state()) {
                return value;
            }
            // The sender lives as long as `self`.
            let _ = changed.changed().await;
        }
    }

    /// Waits for a signal that `wait` must return for.
    pub async fn interrupted(&self) -> i32 {
        self.until(|state| state.pending.first().copied()).await
    }

    /// Runs the shell's work, unless a signal ends the shell first (`Err`).
    pub(crate) async fn run<T>(self: &Arc<Self>, work: impl Future<Output = T>) -> Result<T, i32> {
        CURRENT.set(Arc::downgrade(self));
        tokio::select! {
            biased;
            signal = self.until(|state| state.fatal) => Err(signal),
            result = work => Ok(result),
        }
    }

    /// Runs a subshell's work to its end, with the status a signal gives it.
    pub(crate) async fn run_subshell(
        self: Arc<Self>,
        work: impl Future<Output = Result<ExecutionResult, error::Error>>,
    ) -> Result<ExecutionResult, error::Error> {
        let result = self
            .run(work)
            .await
            .unwrap_or_else(|signal| Ok(killed_by(signal)));
        let mut state = self.state();
        state.finished = true;
        if matches!(state.leader, Leader::Pending) {
            state.leader = Leader::Shell;
        }
        drop(state);
        self.changed.send_replace(());
        result
    }

    /// Fails if the script has too many shells alive.
    pub(crate) fn check_live_shells(&self) -> Result<(), error::Error> {
        if self.live.load(Ordering::Relaxed) > crate::limits::Limits::get().shells {
            return Err(error::ErrorKind::TooManySubshells.into());
        }
        Ok(())
    }

    /// Notes a program the shell started, until the returned guard is dropped.
    pub(crate) fn started(self: &Arc<Self>, program: ProcessId) -> StartedProgram {
        let mut state = self.state();
        state.programs.push(program);
        let fatal = state.fatal;
        if matches!(state.leader, Leader::Pending) {
            state.leader = Leader::Program(program);
        }
        drop(state);
        self.changed.send_replace(());
        let started = StartedProgram::new(self.clone(), program);
        if let Some(signal) = fatal {
            end_program(program, signal);
        }
        started
    }

    /// Marks the shell as a background job that may be a single program.
    pub(crate) fn may_be_a_program(&self) {
        self.state().leader = Leader::Pending;
    }

    /// Settles `$!` on the shell itself, if it didn't start a program.
    pub(crate) fn is_a_shell(&self) {
        let mut state = self.state();
        if matches!(state.leader, Leader::Pending) {
            state.leader = Leader::Shell;
            drop(state);
            self.changed.send_replace(());
        }
    }

    /// Returns the ID `$!` gives for the job: the program's own, if it is one, so
    /// that other programs and later scripts can use it.
    pub(crate) async fn job_id(&self) -> ProcessId {
        let settled = self.until(|state| match state.leader {
            Leader::Pending => None,
            Leader::Program(id) => Some(id),
            Leader::Shell => Some(self.id),
        });
        // A slow expansion in the job's command holds up the program's start.
        if let Ok(id) = tokio::time::timeout(Duration::from_secs(1), settled).await {
            return id;
        }
        self.is_a_shell();
        self.known_job_id()
    }

    /// Returns the job's ID as far as it's known.
    pub fn known_job_id(&self) -> ProcessId {
        match self.state().leader {
            Leader::Program(id) => id,
            Leader::Pending | Leader::Shell => self.id,
        }
    }

    /// Returns whether the given ID names the job.
    pub fn is_job(&self, id: ProcessId) -> bool {
        self.id == id || self.known_job_id() == id
    }
}

impl Drop for ScriptProcess {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::Relaxed);
        let mut live = lock(&LIVE);
        if live.get(&self.id).is_some_and(|p| p.strong_count() == 0) {
            live.remove(&self.id);
        }
    }
}

/// Keeps a program on its shell's list until it has exited.
pub(crate) struct StartedProgram(Arc<ScriptProcess>, ProcessId);

/// The running programs scripts started, with the signal that ended each, if any.
/// Windows reports only an exit code, which doesn't tell.
#[cfg(windows)]
static PROGRAMS: LazyLock<Mutex<HashMap<ProcessId, Option<i32>>>> = LazyLock::new(Mutex::default);

#[cfg(windows)]
fn note_signal(program: ProcessId, signal: i32) {
    if let Some(ended_by) = lock(&PROGRAMS).get_mut(&program) {
        ended_by.get_or_insert(signal);
    }
}

impl StartedProgram {
    fn new(shell: Arc<ScriptProcess>, program: ProcessId) -> Self {
        #[cfg(windows)]
        lock(&PROGRAMS).insert(program, None);
        Self(shell, program)
    }

    /// Returns the program's result, which accounts for a signal that ended it.
    #[cfg_attr(
        not(windows),
        allow(clippy::unused_self, reason = "only needed on Windows")
    )]
    pub(crate) fn exited(
        &self,
        result: std::io::Result<ExecutionResult>,
    ) -> std::io::Result<ExecutionResult> {
        #[cfg(windows)]
        if let Some(signal) = lock(&PROGRAMS).get(&self.1).copied().flatten() {
            return result.map(|_| killed_by(signal));
        }
        result
    }
}

impl Drop for StartedProgram {
    fn drop(&mut self) {
        #[cfg(windows)]
        lock(&PROGRAMS).remove(&self.1);
        let mut state = self.0.state();
        if let Some(at) = state.programs.iter().position(|p| *p == self.1) {
            state.programs.swap_remove(at);
        }
    }
}

/// Sends a signal to a shell or a real process, or with signal 0 checks for it.
/// Refuses to signal the host itself, which would end every other script with it.
pub fn send(id: ProcessId, signal: i32) -> Result<(), error::Error> {
    if let Some(process) = ScriptProcess::find(id) {
        if signal != 0 {
            process.signal(signal);
        }
        return Ok(());
    }
    let host = i32::try_from(std::process::id()).is_ok_and(|host| host == id);
    if id >= FIRST_ID || (host && signal != 0) || id == -1 {
        return Err(error::ErrorKind::FailedToSendSignal.into());
    }
    send_to_real_process(id, signal)
}

#[cfg(unix)]
fn send_to_real_process(id: ProcessId, signal: i32) -> Result<(), error::Error> {
    use nix::{sys::signal, unistd};
    // Zero and the host's own group would reach the host too.
    if id == 0 || (id < 0 && signal != 0 && unistd::getpgrp().as_raw() == -id) {
        return Err(error::ErrorKind::FailedToSendSignal.into());
    }
    let signal = match signal {
        0 => None,
        number => Some(
            signal::Signal::try_from(number)
                .map_err(|_| error::ErrorKind::InvalidSignal(number.to_string()))?,
        ),
    };
    signal::kill(unistd::Pid::from_raw(id), signal)
        .map_err(|_errno| error::ErrorKind::FailedToSendSignal.into())
}

#[cfg(windows)]
fn send_to_real_process(id: ProcessId, signal: i32) -> Result<(), error::Error> {
    use std::process::{Command, Stdio};
    if signal != 0 {
        note_signal(id, signal);
    }
    let id = id.to_string();
    let mut command = if signal == 0 {
        let mut command = Command::new("tasklist");
        command.args(["/FI", &format!("PID eq {id}"), "/NH", "/FO", "CSV"]);
        command
    } else {
        let mut command = Command::new("taskkill");
        command.args(["/F", "/PID", &id]);
        command
    };
    let output = command.stdin(Stdio::null()).output()?;
    let found =
        signal != 0 || String::from_utf8_lossy(&output.stdout).contains(&format!("\"{id}\""));
    if output.status.success() && found {
        Ok(())
    } else {
        Err(error::ErrorKind::FailedToSendSignal.into())
    }
}

#[cfg(not(any(unix, windows)))]
fn send_to_real_process(_id: ProcessId, _signal: i32) -> Result<(), error::Error> {
    Err(error::ErrorKind::FailedToSendSignal.into())
}

/// The result of a shell that a signal ended.
pub(crate) fn killed_by(signal: i32) -> ExecutionResult {
    ExecutionResult::new(u8::try_from(128 + signal).unwrap_or(u8::MAX))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(unix)]
fn ignored_by_default(signal: i32) -> bool {
    use nix::sys::signal::Signal;
    matches!(
        Signal::try_from(signal),
        Ok(Signal::SIGCHLD
            | Signal::SIGCONT
            | Signal::SIGURG
            | Signal::SIGWINCH
            | Signal::SIGSTOP
            | Signal::SIGTSTP
            | Signal::SIGTTIN
            | Signal::SIGTTOU)
    )
}

#[cfg(not(unix))]
const fn ignored_by_default(signal: i32) -> bool {
    // SIGCHLD to SIGURG, and SIGWINCH.
    matches!(signal, 17..=23 | 28)
}

#[cfg(unix)]
fn end_program(program: ProcessId, signal: i32) {
    if let Ok(signal) = nix::sys::signal::Signal::try_from(signal) {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(program), signal);
    }
}

#[cfg(windows)]
fn end_program(program: ProcessId, signal: i32) {
    use std::process::{Command, Stdio};
    note_signal(program, signal);
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &program.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(not(any(unix, windows)))]
const fn end_program(_program: ProcessId, _signal: i32) {}
