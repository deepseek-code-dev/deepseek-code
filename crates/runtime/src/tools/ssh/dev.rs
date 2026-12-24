//! Logins for remote development: the same saved connections, client options
//! and shared login as the `SSH` tool, for a long-lived command.
use super::*;

pub(crate) struct Host {
    ssh: PathBuf,
    profile: Profile,
}

impl Host {
    /// `target` is a saved connection, an alias from `~/.ssh/config` or
    /// `user@host`.
    pub(crate) fn open(data_dir: &Path, target: &str) -> Result<Self> {
        let store = crate::tools::connections::path(data_dir);
        let saved = open(&store)?
            .query_row(
                &format!("SELECT {COLUMNS} FROM ssh_connections WHERE name = ?1"),
                [target],
                read_profile,
            )
            .optional()?;
        let mut profile = match saved {
            Some(profile) => profile,
            None => profile_from_input(&json!({"name": target, "host": target}), "/")?,
        };
        let vault = |value: &Option<String>| {
            value.as_ref().is_some_and(|text| text.starts_with(VAULT_PREFIX))
        };
        ensure!(
            !vault(&profile.username) && !vault(&profile.password),
            "The login of `{target}` is in the Vault, which remote development cannot read because it also connects again without you. Use key login for this host."
        );
        profile.resolve()?;
        Ok(Self {
            ssh: find_on_path("ssh").context("ssh client not found on PATH")?,
            profile,
        })
    }

    /// The client process for the user's own shell in a remote folder: program,
    /// arguments and environment, for a caller that opens the terminal.
    pub(crate) async fn shell(&self, folder: &str) -> Result<std::process::Command> {
        let folder = folder.replace('\'', r"'\''");
        let command = self
            .command(&format!("cd '{folder}' && exec \"$SHELL\" -l"))
            .await?;
        let plain = command.as_std();
        let mut shell = std::process::Command::new(plain.get_program());
        // `-T` is for commands without a terminal.
        shell.arg("-tt").args(plain.get_args().filter(|arg| *arg != "-T"));
        for (name, value) in plain.get_envs() {
            if let Some(value) = value {
                shell.env(name, value);
            }
        }
        Ok(shell)
    }

    /// The client process for one remote command, logged in. The standard
    /// input is closed; a caller that needs it replaces it.
    pub(crate) async fn command(&self, command: &str) -> Result<Command> {
        let login = tokio::time::timeout(
            Duration::from_secs(30),
            shared::connect(&self.ssh, &self.profile, false, 30_000),
        )
        .await
        .context("SSH login timed out")??;
        match login {
            shared::Login::Ready { control, .. } => {
                let mut command = ssh_command(&self.ssh, &self.profile, &control, command)?;
                // Ctrl+C in the terminal stops one command, not the connection.
                // The client never reads the terminal: it runs without prompts.
                #[cfg(unix)]
                command.process_group(0);
                Ok(command)
            }
            shared::Login::Failed(value) => {
                let reason = value["stderr"].as_str().unwrap_or_default().trim();
                let reason = crate::services::compaction::credentials::masked(
                    if reason.is_empty() { "SSH login failed" } else { reason },
                    self.profile.password.as_slice(),
                );
                bail!("{reason}")
            }
        }
    }
}

/// Text of a finished local helper such as `ssh-keygen`, or nothing.
async fn helper(command: &mut Command) -> Option<String> {
    command.stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(crate::tools::CREATE_NO_WINDOW);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// What to show before the first login to a host whose key is not known yet;
/// `None` for a known host.
pub(crate) async fn unknown_key(data_dir: &Path, target: &str) -> Result<Option<String>> {
    crate::subprocess::check()?;
    let host = Host::open(data_dir, target)?;
    let mut query = Command::new(&host.ssh);
    query.arg("-G");
    if host.profile.password.is_some() {
        // The same as for the login itself, which reads no configuration.
        query.args(["-F", "none"]);
    }
    if let Some(port) = host.profile.port {
        query.arg("-p").arg(port.to_string());
    }
    let options = helper(query.arg(&host.profile.host)).await.unwrap_or_default();
    let option = |name: &str| {
        options.lines().find_map(|line| {
            let (key, value) = line.split_once(' ')?;
            (key == name && value != "none").then(|| value.to_owned())
        })
    };
    let name = option("hostname").unwrap_or_else(|| host.profile.host.clone());
    let port = option("port").unwrap_or_else(|| "22".into());
    let listed = option("hostkeyalias").unwrap_or_else(|| {
        if port == "22" { name.clone() } else { format!("[{name}]:{port}") }
    });
    let mut files = option("userknownhostsfile")
        .unwrap_or_else(|| "~/.ssh/known_hosts ~/.ssh/known_hosts2".into());
    files.push(' ');
    files.push_str(&option("globalknownhostsfile").unwrap_or_default());
    for file in files.split_whitespace() {
        let file = match (file.strip_prefix("~/"), dirs::home_dir()) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(file),
        };
        let mut find = Command::new("ssh-keygen");
        if file.is_file() && helper(find.args(["-F", &listed, "-f"]).arg(&file)).await.is_some() {
            return Ok(None);
        }
    }
    if option("proxyjump").is_some() || option("proxycommand").is_some() {
        return Ok(Some(
            "It is reached through another host, so its key cannot be shown here.".into(),
        ));
    }
    let mut scan = Command::new("ssh-keyscan");
    let keys = helper(scan.args(["-T", "10", "-p", &port, &name]))
        .await
        .with_context(|| format!("Cannot reach {name} on port {port}"))?;
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), format!("{keys}\n"))?;
    let shown = helper(Command::new("ssh-keygen").arg("-lf").arg(file.path())).await;
    Ok(Some(shown.context("Reading the host key failed")?))
}
