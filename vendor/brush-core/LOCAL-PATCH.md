# Local patch to brush-core 0.6.0

The source and MIT license are from the crates.io release. The embedded shell runs
inside the host process, because iOS cannot start child processes. The patch makes
scripts behave as in bash there, and keeps them from taking the host down.

- **Identities** (`src/scripts.rs`): every shell has an ID for `$$`, `$!` and
  `$BASHPID`, and receives signals sent to that ID. `kill` can end a subshell or the
  script but never the host. Trapped signals run their handlers between commands.
- **Jobs** (`src/jobs.rs`): background jobs are found by process ID, and their
  statuses are kept for `wait`.
- **Threads** (`src/interp.rs`): process substitutions, `&` jobs and coprocesses run
  through `spawn_blocking`. As tasks of the same thread they never ran while a builtin
  such as `read` waited for them.
- **Stopping**: each command yields to the runtime and looks for a signal, and a read
  from a pipe ends with its shell (`sys/os_pipes.rs`).
- **Limits** (`src/limits.rs`): recursion, nesting, live subshells, and the size of
  values, arrays and brace expansions end in an error. They used to overflow the stack
  or exhaust memory, which aborts the process. The limits shrink with the device's memory.
  Live subshells may together take a quarter of it, counted at what one takes on its
  stack in this kind of build.
- **Failed pipeline** (`Shell::last_failed_pipeline`): the host can tell which command
  set the script's status, so a search without matches is not reported as a failure.
- **Substitutions** (`Shell::in_substitution`): a builtin can tell that `$(...)` or
  `<(...)` reads its output, so `rg` leaves out its default line numbers there.
- **Closed pipes** (`execute_builtin_command`): a builtin that writes to a pipe nothing
  reads ends its subshell or pipeline stage, as SIGPIPE does, unless the script traps it.
- **iOS** (`sys/unix/users_ios.rs`): the crate builds there; it can't start programs.
- **Language**: `select` (with the patched `brush-parser`), `globstar`, and substitution
  output that isn't UTF-8.
- **Files** (`src/shell/fs.rs`): the host can refuse to let redirections and `source`
  open a file (`set_open_guard`). Closing a SQLite database in the host process would
  release the locks the host itself holds on it.
- **Windows**: `read -t` works on pipes; a substitution's output is read on the shell's
  own thread, since nested ones used up tokio's blocking pool and then hung every script;
  `trap` knows the usual signal names, and a program ended by `kill` has the status
  128 + signal; programs get a temporary file for `<(...)`, so they start once its output
  is complete, and `>(...)` works only with builtins. The `time` feature of tokio is declared.

The host must run scripts and subshells on threads that called
`limits::note_stack_size`; see `crates/core/src/tools/brush_shell/script_thread.rs`.
`wait` and `kill` are in `process_builtins.rs` next to it, replacing those of
`brush-builtins`.

`Cargo.toml` omits the development dependencies, example and test targets and lint
settings, and examples and tests are not copied. The tests of the patch are in
`crates/core/src/tools/brush_shell/bash_compat_tests.rs`. To run the crate's own tests,
copy it elsewhere and add `anyhow`, `pretty_assertions` (feature `unstable`),
`tempfile` and `tokio` (feature `full`) as development dependencies.
