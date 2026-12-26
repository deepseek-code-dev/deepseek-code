use super::*;
use crate::tools::vault;
use anyhow::{bail, Context};
use deepseek_code_vault::{valid_name, References, Zeroizing};

pub(super) const NAME: &str = "dc-vault";
const HELP: &str = "dc-vault status | list [NAME] | get NAME FIELD | exists NAME [FIELD] | audit [NAME]  [--json]\ndc-vault set NAME FIELD --stdin (pipe only, no overwrite)\ndc-vault generate NAME FIELD [--length N] (random password, prints only its reference)\ndc-vault run [--env-file FILE] -- PROGRAM [ARGS...]\nget prints only a vault://NAME/FIELD reference. Use /vault locally to edit credentials.";
const SET_FAILED: &str =
    "Cannot insert Vault field. Use a pipe and a new field in an unlocked Vault.";
const NOT_A_PIPE: &str = "dc-vault set reads the value from a pipe: PROGRAM | dc-vault set NAME FIELD --stdin";
const EMPTY_PIPE: &str = "Nothing was saved: the pipe was empty. The command before it printed no value; check that command.";
const BAD_VALUE: &str = "Nothing was saved: a value is one UTF-8 text of at most 64 KiB, without NUL.";
const GENERATE_FAILED: &str =
    "Cannot save a new password. Use a new field in an unlocked Vault and a length of 12 to 128.";
const FIELD_LIMIT: usize = 65536;
const LOCAL: &str = "No Vault access in this call; lock state unknown. This call lacks an authorized foreground Vault connection, even if the terminal is unlocked.";
const STANDALONE: &str = "This separate process cannot reach the session's Vault; that says nothing about its lock state. Run `dc-vault` directly by name in the built-in shell, not through a path or another program.";

// Only retain fixed diagnostics from the Vault call, never command text, shell
// output or arbitrary I/O errors. The first failure also wins over a failed
// get's deliberately invalid substitution in a later launch.
fn diagnostic(message: &str) -> Option<&'static str> {
    Some(match message {
        LOCAL | "No Vault access" | "Vault foreground access ended" => {
            "VAULT_CONTEXT_UNAVAILABLE: No Vault access in this call; lock state unknown. Direct foreground authorization is missing or ended. Queued input and automatic continuations do not grant it. Ask the user to type a new message directly in the idle local terminal, not to unlock /vault."
        }
        STANDALONE => STANDALONE,
        "Vault locked" | "Vault locked; use /vault locally" | "Vault locked. Unlock in the local /vault panel, not in chat." => {
            "VAULT_LOCKED: Vault locked. Unlock locally with /vault."
        }
        "Expected vault://name/field" => "VAULT_INVALID_REFERENCE: Expected vault://name/field. For literal searches use vault-literal://name/field.",
        "Vault entry or field not found" => "Vault entry or field not found",
        "Vault entry not found" => "Vault entry not found",
        _ => return None,
    })
}

pub(super) fn exit_code(shell: &Shell<BrushExtensions>, result: ExecutionResult) -> i32 {
    let code = i32::from(u8::from(result.exit_code));
    let launcher = shell.process_launcher();
    let Some(reason) = launcher.vault_failure.get() else {
        return code;
    };
    // Report outside the failing command's redirections, without replaying its arguments.
    if let Some(mut stderr) = shell.open_files().try_stderr().cloned() {
        let _ = writeln!(stderr, "dc-vault: {reason}");
    }
    code.max(1)
}

pub(super) fn prepare(
    launcher: &JobProcessLauncher,
    request: &mut LaunchRequest,
) -> std::io::Result<()> {
    if !request
        .args
        .iter()
        .any(|s| s.contains("vault://") || s.contains("vault-literal://"))
        && !request.env.iter().any(|(_, v)| v.contains("vault://"))
    {
        return Ok(());
    }
    References::needs_access(&request.program, &mut request.args, &request.env)
        .map_err(std::io::Error::other)
        .and_then(|needed| {
            if needed {
                resolve(&launcher.mode, request)?;
            }
            Ok(())
        })
        .map_err(|error| {
            if let Some(reason) = diagnostic(&error.to_string()) {
                let _ = launcher.vault_failure.set(reason);
                std::io::Error::other("Vault prevented program launch")
            } else {
                let _ = launcher.vault_failure.set("Vault prevented program launch");
                error
            }
        })
}

fn resolve(mode: &LaunchMode, request: &mut LaunchRequest) -> std::io::Result<()> {
    if let LaunchMode::Sandboxed(client) = mode {
        return client.prepare(request).map_err(std::io::Error::other);
    }
    let refs = vault::current()
        .filter(|_| matches!(mode, LaunchMode::Embedded(_)))
        .ok_or_else(|| std::io::Error::other(LOCAL))?;
    refs.prepare(&request.program, &mut request.args, &mut request.env)
        .map_err(|err| std::io::Error::other(refs.redact(&err.to_string())))
}

pub(super) struct DcVault(Vec<String>);

fn read_value(pipe: impl Read) -> Result<Zeroizing<String>> {
    // Allow one CRLF plus one byte to detect overflow without waiting for EOF.
    let mut bytes = Zeroizing::new(Vec::with_capacity(FIELD_LIMIT + 3));
    pipe.take((FIELD_LIMIT + 3) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    if bytes.is_empty() {
        bail!(EMPTY_PIPE);
    }
    if bytes.len() > FIELD_LIMIT || bytes.contains(&0) {
        bail!(BAD_VALUE);
    }
    let value = std::str::from_utf8(&bytes).map_err(|_| anyhow!(BAD_VALUE))?;
    Ok(Zeroizing::new(value.to_owned()))
}

fn insert(launcher: &LaunchMode, name: &str, field: &str, value: Zeroizing<String>) -> Result<()> {
    match launcher {
        LaunchMode::Sandboxed(client) => client.insert_field(name, field, value),
        LaunchMode::Embedded(_) => vault::current()
            .context(LOCAL)?
            .vault()
            .insert_field(name, field, value),
        LaunchMode::Standalone => bail!(STANDALONE),
    }
}

impl ParseArgs for DcVault {
    fn content(_: &str, _: ContentType, _: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(HELP.into())
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self(
            invocation.args().iter().map(ToString::to_string).collect(),
        ))
    }
}

impl Builtin<BrushExtensions> for DcVault {
    type Error = brush_core::Error;

    async fn execute(
        self,
        mut context: ExecutionContext<'_, BrushExtensions>,
    ) -> Result<ExecutionResult, Self::Error> {
        match self.invoke(&mut context).await {
            Ok(result) => Ok(result),
            Err(error) => {
                let launcher = context.shell.process_launcher();
                if let Some(reason) = diagnostic(&error.to_string()) {
                    let _ = launcher.vault_failure.set(reason);
                } else {
                    let _ = launcher.vault_failure.set("Vault command failed");
                    let _ = writeln!(context.stderr(), "dc-vault: {error}");
                }
                // A failed command substitution must not start a request with an
                // empty credential. This invalid reference fails before spawn.
                let verb = self.0.iter().find(|s| *s != "--json");
                if verb.is_some_and(|s| s == "get") {
                    // Never a bare scheme, which may be a literal grep pattern.
                    let _ = writeln!(context.stdout(), "vault:///");
                }
                Ok(ExecutionResult::new(1))
            }
        }
    }
}

impl DcVault {
    async fn invoke(
        &self,
        context: &mut ExecutionContext<'_, BrushExtensions>,
    ) -> Result<ExecutionResult> {
        let Some((verb, args)) = self.0.split_first() else {
            bail!(HELP)
        };
        if matches!(verb.as_str(), "-h" | "--help" | "help") {
            writeln!(context.stdout(), "{HELP}")?;
            return Ok(ExecutionResult::success());
        }
        let launcher = &context.shell.process_launcher().mode;
        if !matches!(verb.as_str(), "run" | "set" | "generate") {
            let (text, status) = match launcher {
                LaunchMode::Sandboxed(client) => client.query(&self.0)?,
                LaunchMode::Embedded(_) => {
                    deepseek_code_vault::command(vault::current().context(LOCAL)?.vault(), &self.0)?
                }
                LaunchMode::Standalone => bail!(STANDALONE),
            };
            context.stdout().write_all(text.as_bytes())?;
            return Ok(ExecutionResult::new(status as u8));
        }
        if matches!(launcher, LaunchMode::Standalone) {
            bail!(STANDALONE);
        }
        if matches!(launcher, LaunchMode::Embedded(_)) && vault::current().is_none() {
            bail!(LOCAL);
        }
        if verb == "generate" {
            let (name, field, length) = match args {
                [name, field] => (name, field, 24),
                [name, field, flag, length] if flag == "--length" => {
                    (name, field, length.parse().context(GENERATE_FAILED)?)
                }
                _ => bail!(HELP),
            };
            if ![name, field].iter().all(|s| valid_name(s) && !s.starts_with("--")) {
                bail!(GENERATE_FAILED);
            }
            let value = deepseek_code_vault::generate_password(length)
                .map_err(|_| anyhow!(GENERATE_FAILED))?;
            insert(launcher, name, field, value).map_err(|_| anyhow!(GENERATE_FAILED))?;
            writeln!(context.stdout(), "vault://{name}/{field}")?;
            return Ok(ExecutionResult::success());
        }
        if verb == "set" {
            let [name, field, flag] = args else {
                bail!(HELP);
            };
            if flag != "--stdin"
                || ![name, field]
                    .iter()
                    .all(|s| valid_name(s) && !s.starts_with("--"))
            {
                bail!(SET_FAILED);
            }
            let pipe = match context.try_fd(OpenFiles::STDIN_FD) {
                Some(pipe @ OpenFile::PipeReader(_)) => pipe.clone(),
                // Run from a system shell, the pipe is this process's own input.
                Some(stdin @ OpenFile::Stdin(_))
                    if matches!(launcher, LaunchMode::Sandboxed(vault::Client::Host { .. }))
                        && super::process_stdin_is_piped() =>
                {
                    stdin.clone()
                }
                _ => bail!(NOT_A_PIPE),
            };
            let value = tokio::task::spawn_blocking(move || read_value(pipe))
                .await
                .map_err(|_| anyhow!(SET_FAILED))??;
            // A pending pipe read must not keep a foreground capability alive.
            insert(launcher, name, field, value).map_err(|error| {
                let taken = error.to_string() == deepseek_code_vault::FIELD_TAKEN;
                anyhow!(if taken { deepseek_code_vault::FIELD_TAKEN } else { SET_FAILED })
            })?;
            writeln!(context.stdout(), "vault://{name}/{field}")?;
            return Ok(ExecutionResult::success());
        }
        let (file, rest) = match args {
            [opt, path, rest @ ..] if opt == "--env-file" => (Some(path), rest),
            _ => (None, args),
        };
        let [dash, command, params @ ..] = rest else {
            bail!(HELP)
        };
        if dash != "--" || command.contains("vault://") {
            bail!(HELP);
        }
        let program = context
            .shell
            .resolve_external_command(command)
            .context("External program not found")?;
        let mut request = compose_launch_request(
            context,
            &program,
            command,
            params,
            ProgramEnvironment::Command,
        );
        if let Some(file) = file {
            let path = crate::tools::resolve_read_path(
                file,
                &context.shell.working_dir().to_string_lossy(),
            )?;
            for (key, value) in deepseek_code_vault::env_file(Path::new(&path))? {
                request.env.retain(|(k, _)| k != &key);
                request.env.push((key, value));
            }
        }
        request.kill_on_drop = true;
        let mut child = context.shell.process_launcher().spawn(request)?;
        Ok(match child.wait().await? {
            ProcessWaitResult::Completed(result) => result,
            ProcessWaitResult::Stopped => ExecutionResult::stopped(),
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use deepseek_code_vault::{Entry, Fields, Vault};

    #[test]
    fn vault_set_bounds_input_and_removes_only_one_line_ending() -> Result<()> {
        let max = "x".repeat(FIELD_LIMIT);
        assert_eq!(
            read_value(format!("{max}\r\n").as_bytes())?.len(),
            FIELD_LIMIT
        );
        assert_eq!(read_value(&b" a \n\n"[..])?.as_str(), " a \n");
        assert_eq!(read_value(&b"a\r"[..])?.as_str(), "a\r");
        assert!(read_value(format!("{max}x\r\n").as_bytes()).is_err());
        for bad in [b"".as_slice(), b"\n", b"\r\n", b"x\0", b"\xff"] {
            assert!(read_value(bad).is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn vault_set_only_accepts_foreground_pipe_and_never_overwrites() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let vault = Vault::open(dir.path())?;
        vault.initialize(Some("mock passphrase"))?;
        let run = |cmd| execute(cmd, dir.path(), Duration::from_secs(6), None);
        let cmd = "/bin/cat input | dc-vault set demo token --stdin";
        let path = dir.path().join("input");
        std::fs::write(&path, "fixture-first\r\n")?;
        assert_ne!(run(cmd).await?.exit_code, 0);
        vault::scope(Some(vault.clone()), async {
            let out = run(cmd).await?;
            assert_eq!(out.exit_code, 0, "{}", out.stderr);
            assert_eq!(out.stdout, "vault://demo/token\n");
            assert!(out.stderr.is_empty());
            std::fs::write(&path, "fixture-second")?;
            for invalid in [
                cmd,
                "dc-vault set new token --stdin",
                "dc-vault set new token --stdin < input",
                "/bin/cat input | dc-vault set new token fixture-inline",
                "/bin/cat input | dc-vault set new token --stdin fixture-inline",
                "/bin/cat input | dc-vault set bad/name token --stdin",
                "/bin/cat input | dc-vault set new .. --stdin; true",
            ] {
                let out = run(invalid).await?;
                assert_ne!(out.exit_code, 0);
                assert!(out.stdout.is_empty());
                assert!(!out.stderr.contains("fixture-"));
            }
            // Producers that take a moment, behind other stages and conditions.
            for (field, command) in [
                ("slow", "/bin/sh -c 'sleep 0.3; echo fixture-slow' | dc-vault set late slow --stdin"),
                ("stages", "set -eo pipefail; test \"$(readlink /proc/self/exe)\" != x && A=1 B=2 /bin/sh -c 'sleep 0.3; echo fixture-stages' 2>/dev/null | /bin/cat 2>/dev/null | dc-vault set late stages --stdin && dc-vault exists late stages --json"),
                ("exact", "/bin/sh -c 'sleep 0.3; printf fixture-exact' | /bin/cat | dc-vault set late exact --stdin"),
            ] {
                let out = run(command).await?;
                assert_eq!(out.exit_code, 0, "{field}: {}", out.stderr);
                let saved = vault::current().unwrap().expand(&format!("vault://late/{field}"))?;
                assert_eq!(saved, format!("fixture-{field}"));
            }
            vault.delete("late")?;
            // Each cause says what to check.
            for (command, reason) in [
                (cmd, deepseek_code_vault::FIELD_TAKEN),
                ("dc-vault set new token --stdin < input", NOT_A_PIPE),
                ("/bin/false | dc-vault set new token --stdin", EMPTY_PIPE),
                ("/usr/bin/printf 'a\\0b' | dc-vault set new token --stdin", BAD_VALUE),
            ] {
                let err = run(command).await?.stderr;
                assert!(err.contains(reason), "{command}: {err}");
            }
            assert_eq!(vault.list()?.len(), 1);
            assert_eq!(
                vault::current().unwrap().expand("vault://demo/token")?,
                "fixture-first"
            );
            vault.lock();
            let out = run("/bin/cat input | dc-vault set new token --stdin").await?;
            assert_ne!(out.exit_code, 0);
            assert!(out.stdout.is_empty() && !out.stderr.contains("fixture-"));
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn vault_generate_saves_a_password_and_prints_only_its_reference() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let vault = Vault::open(dir.path())?;
        vault.initialize(Some("mock passphrase"))?;
        let run = |cmd| execute(cmd, dir.path(), Duration::from_secs(6), None);
        assert_ne!(run("dc-vault generate zip password").await?.exit_code, 0);
        vault::scope(Some(vault.clone()), async {
            let out = run("dc-vault generate zip password && dc-vault generate zip long --length 64").await?;
            assert_eq!(out.exit_code, 0, "{}", out.stderr);
            assert_eq!(out.stdout, "vault://zip/password\nvault://zip/long\n");
            let value = |field| vault::current().unwrap().expand(&format!("vault://zip/{field}"));
            let first = value("password")?;
            assert!(first.len() == 24 && first.bytes().all(|b| b.is_ascii_alphanumeric()));
            assert_eq!(value("long")?.len(), 64);
            // A program gets the value inside one argument, as `7z -p` needs it.
            let out = run("/bin/sh -c 'test \"$1\" != \"${1#-p}\" && printf %s \"${#1}\"' sh -pvault://zip/password").await?;
            assert_eq!(out.stdout, "26", "{}", out.stderr);
            for invalid in [
                "dc-vault generate zip password",
                "dc-vault generate zip short --length 4",
                "dc-vault generate zip huge --length 4096",
                "dc-vault generate bad/name password",
                "dc-vault generate zip",
            ] {
                let out = run(invalid).await?;
                assert_ne!(out.exit_code, 0, "{invalid}");
                assert!(out.stdout.is_empty(), "{invalid}");
            }
            assert_eq!(value("password")?, first);
            vault.lock();
            assert_ne!(run("dc-vault generate other password").await?.exit_code, 0);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn vault_set_sandbox_pipe_only_logs_reference_or_safe_error() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let vault = Vault::open(dir.path())?;
        vault.initialize(Some("mock passphrase"))?;
        std::fs::write(dir.path().join("input"), "fixture-\"sandbox\"\n")?;
        vault::scope(Some(vault), async {
            let mode = LaunchMode::Sandboxed(vault::Client::Channel(vault::bridge::Client::for_test()?));
            let mut shell = build_brush_shell(dir.path().into(), mode, false).await?;
            let cmd = "/bin/cat input | dc-vault set demo token --stdin >out 2>err";
            let result = shell.run_dash_c_command(cmd).await?;
            assert_eq!(exit_code(&shell, result), 0);
            assert_eq!(
                std::fs::read_to_string(dir.path().join("out"))?,
                "vault://demo/token\n"
            );
            assert_eq!(
                vault::current().unwrap().expand("vault://demo/token")?,
                "fixture-\"sandbox\""
            );
            let result = shell.run_dash_c_command(cmd).await?;
            assert_ne!(u8::from(result.exit_code), 0);
            assert!(std::fs::read(dir.path().join("out"))?.is_empty());
            let err = std::fs::read_to_string(dir.path().join("err"))?;
            assert!(err.contains(deepseek_code_vault::FIELD_TAKEN) && !err.contains("fixture-"));
            Ok(())
        })
        .await
    }

    /// What `dc-vault` does when a system shell runs it as a process of its own.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_system_shell_gets_only_the_entries_its_command_names() -> Result<()> {
        use crate::tools::brush_mcp::start_bridge;
        let dir = tempfile::tempdir()?;
        let vault = Vault::open(dir.path())?;
        vault.initialize(Some("mock passphrase"))?;
        for name in ["demo", "other"] {
            let secret = Zeroizing::new(format!("fixture-{name}"));
            let entry = Entry {
                name: name.into(),
                fields: vec!["token".into()],
                ..Default::default()
            };
            vault.save(&entry, &Fields::from([("token".into(), secret)]))?;
        }
        assert!(vault::ShellAccess::for_command("dc-vault list").is_none());
        let run = async |bridge: &crate::tools::brush_mcp::BrushMcpBridge, script: &str| {
            let mode = LaunchMode::Sandboxed(vault::Client::Host {
                addr: bridge.addr.clone(),
                token: bridge.token.clone(),
            });
            let mut shell = build_brush_shell(dir.path().into(), mode, false).await?;
            let script = format!("{{ {script}; }} >out 2>err");
            let result = shell.run_dash_c_command(script).await?;
            let code = exit_code(&shell, result);
            let read = |name| std::fs::read_to_string(dir.path().join(name));
            Ok::<_, anyhow::Error>((code, read("out")?, read("err")?))
        };
        let use_demo = "dc-vault run -- /bin/echo vault://demo/token";
        let bridge = vault::scope(Some(vault.clone()), async {
            let access = vault::ShellAccess::for_command(use_demo);
            let bridge = start_bridge(None, access).await?;
            let (code, out, _) = run(&bridge, "dc-vault get demo token").await?;
            assert_eq!((code, out.as_str()), (0, "vault://demo/token\n"));
            let (code, out, err) = run(&bridge, use_demo).await?;
            assert_eq!((code, out.as_str()), (0, "fixture-demo\n"), "{err}");
            // Another program that asks for an entry the command doesn't name.
            let (code, out, err) =
                run(&bridge, "dc-vault run -- /bin/echo vault://other/token").await?;
            assert_ne!(code, 0);
            assert!(!out.contains("fixture-") && !err.contains("fixture-"));
            Ok::<_, anyhow::Error>(bridge)
        })
        .await?;
        // The access ends with the call, even if the bridge is still there.
        let (code, out, _) = run(&bridge, use_demo).await?;
        assert_ne!(code, 0);
        assert!(!out.contains("fixture-"));
        Ok(())
    }

    #[tokio::test]
    async fn vault_search_literals_do_not_require_a_capability() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("text"), "vault://demo/token\n")?;
        let run = |cmd| execute(cmd, dir.path(), Duration::from_secs(6), None);
        for command in [
            "git init -q && git add text && git grep --cached -Il -E '(private|vault://)'",
            "git grep --cached -Fl 'vault-literal://demo/token'",
            "grep -Fl 'vault://' text",
            "grep -Fl 'vault-literal://demo/token' text",
            "rg -l 'vault://|private' text",
            "rg -l 'vault-literal://demo/token' text",
        ] {
            let out = run(command).await?;
            assert_eq!(out.exit_code, 0, "{command}: {}", out.stderr);
            assert_eq!(out.stdout.trim(), "text", "{command}");
        }
        for command in [
            "git grep --cached -Fl 'vault://demo/token'",
            "grep 'vault:///token' text",
            "grep 'vault://demo/' text",
            "KEY=vault://demo/token grep 'vault-literal://demo/token' text",
        ] {
            let out = run(command).await?;
            assert_ne!(out.exit_code, 0, "{command}");
            assert!(out.stdout.is_empty() && out.stderr.contains("dc-vault:"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn vault_compound_errors_preserve_the_first_cause_and_block_launch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let vault = Vault::open(dir.path())?;
        vault.initialize(Some("mock passphrase"))?;
        vault.lock();
        let get = r#"/bin/sh -c ': >marker' "$(dc-vault get demo token 2>/dev/null)"; true"#;
        for (access, command, reason) in [
            (None, get, "VAULT_CONTEXT_UNAVAILABLE"),
            (Some(vault.clone()), get, "VAULT_LOCKED"),
            (
                Some(vault),
                "/bin/sh -c ': >marker' vault://demo; true",
                "VAULT_INVALID_REFERENCE",
            ),
        ] {
            let out = vault::scope(
                access,
                execute(command, dir.path(), Duration::from_secs(6), None),
            )
            .await?;
            assert_ne!(out.exit_code, 0);
            assert!(!dir.path().join("marker").exists());
            assert!(out.stderr.contains(reason), "{}", out.stderr);
            assert_eq!(out.stderr.matches("VAULT_").count(), 1, "{}", out.stderr);
            assert!(!out.stderr.contains("Vault operation failed"));
            if command == get {
                assert!(!out.stderr.contains("Expected vault://name/field"));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn vault_status_distinguishes_missing_access_from_a_locked_vault() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let vault = Vault::open(dir.path())?;
        vault.initialize(Some("mock passphrase"))?;
        vault.lock();
        let cmd = "dc-vault status --json";
        let status = || execute(cmd, dir.path(), Duration::from_secs(6), None);
        let denied = status().await?;
        assert_eq!(denied.exit_code, 1);
        assert!(denied.stdout.is_empty());
        assert!(denied.stderr.contains("lock state unknown"));
        assert!(denied.stderr.contains("/vault"));
        let locked = vault::scope(Some(vault), status()).await?;
        assert_eq!(locked.exit_code, 0);
        assert_eq!(locked.stdout.trim(), r#"{"state":"locked"}"#);
        Ok(())
    }

    #[tokio::test]
    async fn vault_errors_survive_later_success_and_redirected_pipelines() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let run = |cmd| execute(cmd, dir.path(), Duration::from_secs(6), None);
        for command in [
            "dc-vault list cloudflare; printf 'ok'",
            "set +o pipefail; dc-vault list 2>/dev/null | /bin/cat; printf ok",
            "value=$(dc-vault list 2>/dev/null); printf ok",
            "/bin/sh -c ': >marker' vault://demo/token; printf ok",
            r#"/bin/sh -c ': >marker' "$(dc-vault --json get demo token)"; printf ok"#,
        ] {
            let out = run(command).await?;
            assert_eq!(out.exit_code, 1, "{command}: {}", out.stderr);
            assert_eq!(out.stdout, "ok", "{command}");
            assert!(out.stderr.contains("/vault"), "{command}: {}", out.stderr);
            assert!(!dir.path().join("marker").exists());
        }
        assert_eq!(run("dc-vault list; exit 7").await?.exit_code, 7);
        let ordinary = run("false; echo 'dc-vault: failed' >&2; true").await?;
        assert_eq!(ordinary.exit_code, 0);
        Ok(())
    }

    #[tokio::test]
    async fn vault_exists_miss_and_program_status_remain_branchable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let vault = Vault::open(dir.path())?;
        vault.initialize(Some("mock passphrase"))?;
        let out = vault::scope(
            Some(vault),
            execute(
                "if dc-vault exists missing; then exit 9; fi; dc-vault run -- /bin/sh -c 'exit 7' || printf handled",
                dir.path(),
                Duration::from_secs(6),
                None,
            ),
        )
        .await?;
        assert_eq!(out.exit_code, 0, "{}", out.stderr);
        assert_eq!(out.stdout, "false\nhandled");
        Ok(())
    }

    #[tokio::test]
    async fn vault_sandbox_query_failure_survives_pipeline_without_pipefail() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let vault = Vault::open(dir.path())?;
        vault.initialize(Some("mock passphrase"))?;
        vault::scope(Some(vault), async {
            let mode = LaunchMode::Sandboxed(vault::Client::Channel(vault::bridge::Client::for_test()?));
            let mut shell = build_brush_shell(dir.path().into(), mode, false).await?;
            let result = shell
                .run_dash_c_command("dc-vault list missing | /bin/cat".to_owned())
                .await?;
            assert_eq!(u8::from(result.exit_code), 0);
            assert_eq!(exit_code(&shell, result), 1);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn vault_brush_substitution_env_logs_and_revocation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let vault = Vault::open(dir)?;
        vault.initialize(Some("mock passphrase"))?;
        let secret = "fixture $() \" ' ;";
        vault.save(
            &Entry {
                name: "demo".into(),
                fields: vec!["token".into()],
                ..Default::default()
            },
            &Fields::from([("token".into(), Zeroizing::new(secret.to_owned()))]),
        )?;
        std::fs::write(dir.join("refs.env"), "KEY=vault://demo/token")?;
        let run = |cmd| execute(cmd, dir, Duration::from_secs(6), None);
        let deferred = vault::scope(Some(vault.clone()), async {
            let out = run(r#"echo "$(dc-vault get demo token)"; /bin/echo "x:$(dc-vault get demo token)" | /bin/cat; KEY=vault://demo/token /bin/sh -c 'echo "$KEY" >&2'; dc-vault run --env-file refs.env -- /bin/sh -c 'echo "$KEY"; exit 7'"#).await?;
            assert_eq!(out.exit_code,7,"{}",out.stderr);
            assert_eq!(out.stdout,"vault://demo/token\nx:[REDACTED]\n[REDACTED]\n");
            assert_eq!(out.stderr,"[REDACTED]\n");
            let logs = (dir.join("stdout"),dir.join("stderr"));
            let bg = spawn_background_thread("/bin/echo vault://demo/token".into(),dir.into(),None,None,logs.clone(),None)?;
            assert_eq!(bg.rx.await??.exit_code,0);
            assert_eq!(std::fs::read_to_string(logs.0)?,"[REDACTED]\n");
            let failed = run("/bin/sh -c ': >marker' \"$(dc-vault get demo missing)\"; true").await?;
            assert_ne!(failed.exit_code,0);
            assert!(!dir.join("marker").exists());
            Ok::<_,anyhow::Error>(vault::carry(async { vault::current().is_some() }))
        }).await?;
        assert!(!deferred.await);
        assert_ne!(run("dc-vault list").await?.exit_code, 0);
        assert_ne!(run("/bin/echo vault://demo/token").await?.exit_code, 0);
        Ok(())
    }
}
