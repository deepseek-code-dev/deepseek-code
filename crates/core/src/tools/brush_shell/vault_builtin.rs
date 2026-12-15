use super::*;
use crate::tools::vault;
use anyhow::{bail, Context};

pub(super) const NAME: &str = "dc-vault";
const HELP: &str = "dc-vault status | list [NAME] | get NAME FIELD | exists NAME [FIELD] | audit [NAME]  [--json]\ndc-vault run [--env-file FILE] -- PROGRAM [ARGS...]\nget prints only a vault://NAME/FIELD reference. Use /vault locally to edit credentials.";
const LOCAL: &str = "Vault requires a local foreground Brush call.";

pub(super) fn exit_code(shell: &Shell<BrushExtensions>, result: ExecutionResult) -> i32 {
    let code = i32::from(u8::from(result.exit_code));
    let launcher = shell.process_launcher();
    if !launcher.vault_failed.load(Ordering::Relaxed) {
        return code;
    }
    // Report outside the failing command's redirections, without replaying its arguments.
    if let Some(mut stderr) = shell.open_files().try_stderr().cloned() {
        let _ = writeln!(stderr, "dc-vault: Vault operation failed. Open /vault locally to unlock or check the entry and field.");
    }
    code.max(1)
}

pub(super) fn prepare(
    launcher: &JobProcessLauncher,
    request: &mut LaunchRequest,
) -> std::io::Result<()> {
    if !request.args.iter().any(|s| s.contains("vault://"))
        && !request.env.iter().any(|(_, v)| v.contains("vault://"))
    {
        return Ok(());
    }
    resolve(&launcher.mode, request).inspect_err(|_| {
        launcher.vault_failed.store(true, Ordering::Relaxed);
    })
}

fn resolve(mode: &LaunchMode, request: &mut LaunchRequest) -> std::io::Result<()> {
    #[cfg(unix)]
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
                launcher.vault_failed.store(true, Ordering::Relaxed);
                let _ = writeln!(context.stderr(), "dc-vault: {error}");
                // A failed command substitution must not start a request with an
                // empty credential. This invalid reference fails before spawn.
                let verb = self.0.iter().find(|s| *s != "--json");
                if verb.is_some_and(|s| s == "get") {
                    let _ = writeln!(context.stdout(), "vault://");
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
        if verb != "run" {
            let (text, status) = match launcher {
                #[cfg(unix)]
                LaunchMode::Sandboxed(client) => client.query(&self.0)?,
                LaunchMode::Embedded(_) => {
                    deepseek_code_vault::command(vault::current().context(LOCAL)?.vault(), &self.0)?
                }
                LaunchMode::Standalone => bail!(LOCAL),
            };
            context.stdout().write_all(text.as_bytes())?;
            return Ok(ExecutionResult::new(status as u8));
        }
        if matches!(launcher, LaunchMode::Standalone)
            || (matches!(launcher, LaunchMode::Embedded(_)) && vault::current().is_none())
        {
            bail!(LOCAL);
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
    use deepseek_code_vault::{Entry, Fields, Vault, Zeroizing};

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
            let mode = LaunchMode::Sandboxed(vault::bridge::Client::for_test()?);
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
