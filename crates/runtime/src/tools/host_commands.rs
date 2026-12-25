//! Commands the host application adds to the built-in shell and runs in its own
//! process, such as an embedded Python where no program can be started.
use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{compose_launch_request, ProgramEnvironment};
use brush_core::openfiles::{self, OpenFiles};
use brush_core::{ExecutionContext, ExecutionResult};
use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::RwLock;

/// One call. The command owns the streams and closes them by dropping them.
pub struct HostCall<'a> {
    pub name: &'a str,
    pub args: &'a [String],
    pub cwd: &'a Path,
    /// The exported variables of the shell.
    pub env: &'a [(String, String)],
    pub stdin: OwnedFd,
    pub stdout: OwnedFd,
    pub stderr: OwnedFd,
    /// Whether the user or a timeout ended the script. A command that can run
    /// long has to ask, from any thread, and stop.
    pub ended: &'a (dyn Fn() -> bool + Sync),
}

pub struct HostCommand {
    pub name: &'static str,
    /// What the model has to know, as one or more sentences.
    pub about: String,
    pub run: Box<dyn Fn(HostCall<'_>) -> u8 + Send + Sync>,
}

static COMMANDS: RwLock<&[HostCommand]> = RwLock::new(&[]);

/// Sets the commands. The host calls it before it creates an engine, as the tool
/// descriptions must not change within a session. An engine started later in the
/// same process can have other commands; running scripts keep the earlier ones,
/// which are never freed.
pub fn register(commands: Vec<HostCommand>) {
    *COMMANDS.write().unwrap_or_else(|error| error.into_inner()) = commands.leak();
}

pub(super) fn all() -> &'static [HostCommand] {
    *COMMANDS.read().unwrap_or_else(|error| error.into_inner())
}

/// The names for a sentence, or nothing if there are none.
pub(crate) fn names() -> Option<String> {
    let names: Vec<_> = all().iter().map(|command| format!("`{}`", command.name)).collect();
    (!names.is_empty()).then(|| names.join(", "))
}

pub(super) struct HostBuiltin {
    args: Vec<String>,
}

impl ParseArgs for HostBuiltin {
    fn content(
        name: &str,
        _: ContentType,
        _: &ContentOptions,
    ) -> Result<String, brush_core::Error> {
        let about = all().iter().find(|command| command.name == name);
        Ok(about.map_or_else(String::new, |command| format!("{name}: {}", command.about)))
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.args().iter().map(ToString::to_string).collect() })
    }
}

impl<SE: brush_core::ShellExtensions> Builtin<SE> for HostBuiltin {
    type Error = brush_core::Error;

    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let name = context.command_name.clone();
        let Some(command) = all().iter().find(|command| command.name == name) else {
            return Ok(ExecutionResult::new(127));
        };
        let request = compose_launch_request(
            &context,
            Path::new(&name),
            &name,
            &self.args,
            ProgramEnvironment::Exported,
        );
        // A closed stream reads as empty and swallows output.
        let stream = |fd| -> Result<OwnedFd, brush_core::Error> {
            let file = match context.try_fd(fd) {
                Some(file) => file,
                None => openfiles::null()?,
            };
            Ok(file.try_borrow_as_fd()?.try_clone_to_owned()?)
        };
        let process = context.shell.process().clone();
        let ended = move || process.is_ended();
        let call = HostCall {
            name: &name,
            args: &self.args,
            cwd: context.shell.working_dir(),
            env: &request.env,
            stdin: stream(OpenFiles::STDIN_FD)?,
            stdout: stream(OpenFiles::STDOUT_FD)?,
            stderr: stream(OpenFiles::STDERR_FD)?,
            ended: &ended,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (command.run)(call)));
        let status = result.unwrap_or_else(|_| {
            if let Some(mut stderr) = context.try_fd(OpenFiles::STDERR_FD) {
                let _ = writeln!(stderr, "{name}: stopped by an internal error");
            }
            1
        });
        Ok(ExecutionResult::new(if ended() { 143 } else { status }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Read as _;

    fn upper(call: HostCall<'_>) -> u8 {
        let mut text = String::new();
        File::from(call.stdin).read_to_string(&mut text).unwrap();
        let word = call.env.iter().find(|(key, _)| key == "WORD").map(|(_, value)| value.as_str());
        let mut out = File::from(call.stdout);
        writeln!(out, "{} {:?} {:?}", text.trim().to_uppercase(), call.args, word).unwrap();
        writeln!(File::from(call.stderr), "in {}", call.cwd.display()).unwrap();
        7
    }

    fn wait(call: HostCall<'_>) -> u8 {
        while !(call.ended)() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        0
    }

    fn command(name: &'static str, run: fn(HostCall<'_>) -> u8) -> HostCommand {
        HostCommand { name, about: "A test command.".into(), run: Box::new(run) }
    }

    /// The registry holds for the whole process, so one test covers it.
    #[tokio::test]
    async fn host_commands_take_part_in_scripts_and_stop_with_them() {
        register(vec![command("host-old", upper)]);
        register(vec![
            command("host-upper", upper),
            command("host-wait", wait),
            command("host-panic", |_| panic!("expected by the test")),
        ]);
        assert_eq!(names().unwrap(), "`host-upper`, `host-wait`, `host-panic`");
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let run = |script: &'static str, seconds| {
            let timeout = std::time::Duration::from_secs(seconds);
            let cwd = cwd.clone();
            async move {
                super::super::brush_shell::execute(script, &cwd, timeout, None).await.unwrap()
            }
        };
        let output = run("export WORD=x; HIDDEN=y; echo hi | host-upper 'a b' | tr -d '\"'; echo ${PIPESTATUS[1]}", 10).await;
        assert_eq!(output.stdout, "HI [a b] Some(x)\n7\n");
        assert_eq!(output.stderr.trim(), format!("in {}", cwd.display()));

        let output = run("host-panic || echo status $?", 10).await;
        assert_eq!(output.stdout, "status 1\n");
        assert!(output.stderr.contains("host-panic: stopped by an internal error"), "{}", output.stderr);

        let started = std::time::Instant::now();
        assert!(run("host-wait", 1).await.timed_out);
        assert!(started.elapsed() < std::time::Duration::from_secs(8));
    }
}
