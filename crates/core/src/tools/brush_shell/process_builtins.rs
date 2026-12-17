//! `wait` and `kill` for the embedded shell, whose subshells are not processes.

use super::{
    Builtin, ContentOptions, ContentType, ExecutionContext, ExecutionResult, Invocation, ParseArgs,
    UsageError,
};
use brush_core::scripts::{self, SIGKILL};
use std::io::Write as _;

const NO_SUCH_JOB: u8 = 127;
const USAGE: u8 = 2;

fn arguments(invocation: &Invocation<'_>) -> Vec<String> {
    invocation.args().iter().map(ToString::to_string).collect()
}

pub(super) struct Wait {
    args: Vec<String>,
}

impl ParseArgs for Wait {
    fn content(
        _name: &str,
        _content_type: ContentType,
        _options: &ContentOptions,
    ) -> Result<String, brush_core::Error> {
        Ok("wait [-fn] [-p VAR] [PID | %JOB ...]".into())
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self {
            args: arguments(&invocation),
        })
    }
}

impl<SE: brush_core::ShellExtensions> Builtin<SE> for Wait {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        let (mut next, mut variable, mut pids) = (false, None, Vec::new());
        let mut status = 0;
        let mut args = self.args.iter().map(String::as_str);
        let mut options = true;
        while let Some(arg) = args.next() {
            match arg {
                "--" if options => options = false,
                "-p" if options => variable = args.next(),
                _ if options && arg.len() > 1 && arg.starts_with('-') => {
                    for flag in arg[1..].chars() {
                        match flag {
                            // Jobs here only ever finish, so `-f` is the normal way.
                            'f' => {}
                            'n' => next = true,
                            'p' => variable = args.next(),
                            _ => {
                                writeln!(context.stderr(), "wait: {arg}: invalid option")?;
                                return Ok(ExecutionResult::new(USAGE));
                            }
                        }
                    }
                }
                _ => {
                    options = false;
                    let pid = if arg.starts_with('%') {
                        let job = context.shell.jobs_mut().resolve_job_spec(arg);
                        job.and_then(|job| job.representative_pid())
                    } else {
                        arg.parse().ok()
                    };
                    match pid {
                        Some(pid) => pids.push(pid),
                        None => {
                            writeln!(context.stderr(), "wait: {arg}: no such job")?;
                            status = NO_SUCH_JOB;
                        }
                    }
                }
            }
        }

        let nothing_named = pids.is_empty() && status == 0;
        let process = context.shell.process().clone();
        let jobs = context.shell.jobs_mut();
        let mut unknown = Vec::new();
        let finished = async {
            if next {
                let found = jobs
                    .wait_for_next((!nothing_named).then_some(pids.as_slice()))
                    .await?;
                return Ok::<_, brush_core::Error>(match found {
                    Some((pid, status)) => (Some(pid), status),
                    None => (None, NO_SUCH_JOB),
                });
            }
            if nothing_named {
                jobs.wait_all().await?;
                return Ok((None, 0));
            }
            let mut last = None;
            for pid in pids {
                last = Some(pid);
                status = match jobs.wait_for_pid(pid).await? {
                    Some(status) => status,
                    None => {
                        unknown.push(pid);
                        NO_SUCH_JOB
                    }
                };
            }
            Ok((last, status))
        };
        let (pid, status) = tokio::select! {
            biased;
            // As in bash, a trapped signal ends the wait and then runs its handler.
            signal = process.interrupted() => {
                return Ok(ExecutionResult::new(u8::try_from(128 + signal).unwrap_or(u8::MAX)));
            }
            finished = finished => finished?,
        };
        for pid in unknown {
            writeln!(
                context.stderr(),
                "wait: pid {pid} is not a child of this shell"
            )?;
        }
        if let Some(variable) = variable {
            let pid = pid.map(|pid| pid.to_string()).unwrap_or_default();
            context
                .shell
                .env_mut()
                .set_global(variable, brush_core::ShellVariable::new(pid))?;
        }
        Ok(ExecutionResult::new(status))
    }
}

pub(super) struct Kill {
    args: Vec<String>,
}

impl ParseArgs for Kill {
    fn content(
        _name: &str,
        _content_type: ContentType,
        _options: &ContentOptions,
    ) -> Result<String, brush_core::Error> {
        Ok("kill [-s SIGNAL | -n NUMBER | -SIGNAL] PID | %JOB ...\nkill -l [SIGNAL ...]".into())
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self {
            args: arguments(&invocation),
        })
    }
}

/// Signal names work on every system, though only Unix has more than these.
const COMMON_SIGNALS: [(i32, &str); 5] = [
    (1, "HUP"),
    (2, "INT"),
    (3, "QUIT"),
    (SIGKILL, "KILL"),
    (15, "TERM"),
];
const SIGTERM: i32 = 15;

fn signal_number(text: &str) -> Option<i32> {
    use brush_core::traps::TrapSignal;
    if text == "0" {
        return Some(0);
    }
    let upper = text.to_ascii_uppercase();
    let name = upper.strip_prefix("SIG").unwrap_or(&upper);
    if let Some((number, _)) = COMMON_SIGNALS
        .iter()
        .find(|(number, common)| *common == name || number.to_string() == text)
    {
        return Some(*number);
    }
    match text.parse::<TrapSignal>().ok()? {
        signal @ TrapSignal::Signal(_) => i32::try_from(signal).ok(),
        _ => None,
    }
}

fn signal_name(number: i32) -> Option<String> {
    use brush_core::traps::TrapSignal;
    // A status above 128 stands for the signal that ended a command.
    let number = if number > 128 { number - 128 } else { number };
    if let Some((_, name)) = COMMON_SIGNALS.iter().find(|(common, _)| *common == number) {
        return Some((*name).to_owned());
    }
    match TrapSignal::try_from(number).ok()? {
        signal @ TrapSignal::Signal(_) => {
            Some(signal.as_str().trim_start_matches("SIG").to_owned())
        }
        _ => None,
    }
}

impl<SE: brush_core::ShellExtensions> Builtin<SE> for Kill {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        let mut args = self.args.iter().map(String::as_str).peekable();
        let mut signal = SIGTERM;
        let given = match args.peek().copied() {
            Some("-l" | "-L") => {
                args.next();
                return list_signals(&context, args.collect());
            }
            Some("-s" | "-n") => {
                args.next();
                Some(args.next().unwrap_or_default())
            }
            Some("--") => None,
            Some(arg) if arg.len() > 1 && arg.starts_with('-') => {
                args.next();
                let name = &arg[1..];
                Some(
                    name.strip_prefix(['s', 'n'])
                        .filter(|n| signal_number(n).is_some())
                        .unwrap_or(name),
                )
            }
            _ => None,
        };
        if let Some(given) = given {
            let Some(number) = signal_number(given) else {
                writeln!(
                    context.stderr(),
                    "kill: {given}: invalid signal specification"
                )?;
                return Ok(ExecutionResult::new(1));
            };
            signal = number;
        }
        if args.peek() == Some(&"--") {
            args.next();
        }
        if args.peek().is_none() {
            writeln!(
                context.stderr(),
                "kill: usage: kill [-s SIGNAL | -SIGNAL] PID | %JOB ..."
            )?;
            return Ok(ExecutionResult::new(USAGE));
        }

        let mut status = 0;
        for arg in args {
            let pid = if arg.starts_with('%') {
                let job = context.shell.jobs_mut().resolve_job_spec(arg);
                job.and_then(|job| job.representative_pid())
            } else {
                arg.parse().ok()
            };
            let problem = match pid {
                None if arg.starts_with('%') => "no such job",
                None => "arguments must be process or job IDs",
                // The script's own group holds the host and its other scripts too.
                Some(0) => {
                    let _ = scripts::send(context.shell.main_process_id(), signal);
                    continue;
                }
                Some(pid) if scripts::send(pid, signal).is_ok() => continue,
                Some(pid) if pid == std::process::id() as i32 || pid == -1 => {
                    "not allowed: this would end DeepSeek Code itself"
                }
                Some(_) => "no such process, or not permitted",
            };
            writeln!(context.stderr(), "kill: {arg}: {problem}")?;
            status = 1;
        }
        Ok(ExecutionResult::new(status))
    }
}

fn list_signals<SE: brush_core::ShellExtensions>(
    context: &ExecutionContext<'_, SE>,
    signals: Vec<&str>,
) -> Result<ExecutionResult, brush_core::Error> {
    if signals.is_empty() {
        for number in 1..=64 {
            if let Some(name) = signal_name(number) {
                writeln!(context.stdout(), "{number}) SIG{name}")?;
            }
        }
        return Ok(ExecutionResult::new(0));
    }
    let mut status = 0;
    for signal in signals {
        let found = match signal.parse() {
            Ok(number) => signal_name(number),
            Err(_) => signal_number(signal).map(|number| number.to_string()),
        };
        match found {
            Some(found) => writeln!(context.stdout(), "{found}")?,
            None => {
                writeln!(
                    context.stderr(),
                    "kill: {signal}: invalid signal specification"
                )?;
                status = 1;
            }
        }
    }
    Ok(ExecutionResult::new(status))
}
