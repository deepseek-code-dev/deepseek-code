//! CLI entrypoint for DeepSeek Code's cross-platform Rust Computer Use engine
//! (`dcl cua mcp` stdio MCP server and `dcl cua call <tool>`).

use crate::args::{CuaCommands, CuaHelperCommands};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
#[cfg(target_os = "macos")]
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod status;
#[cfg(unix)]
use status::helper_status;

pub async fn run(action: &CuaCommands, data_dir: &std::path::Path) -> Result<()> {
    use deepseek_code_core::computer_use::new_session;
    match action {
        CuaCommands::Mcp => {
            deepseek_code_core::computer_use::mcp::run_stdio_server(&new_session())
                .await
                .context("CUA stdio MCP server failed")?;
            Ok(())
        }
        CuaCommands::Setup { no_wait } => run_setup(data_dir, *no_wait).await,
        CuaCommands::Helper { action } => run_helper(action, data_dir).await,
        CuaCommands::Call { tool, args } => {
            let parsed: Value = match args.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    serde_json::from_str(raw).context("invalid --args JSON")?
                }
                _ => json!({}),
            };
            let result = new_session()
                .dispatch_tool(tool, &parsed)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            let mut out = json!({
                "ok": true,
                "result": result.value,
            });
            if let Some(shot) = result.screenshot {
                out["screenshot"] = json!({
                    "mime_type": shot.mime_type,
                    "width": shot.width,
                    "height": shot.height,
                    "base64": base64::engine::general_purpose::STANDARD.encode(&shot.png_bytes),
                });
            }
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(())
        }
    }
}

#[cfg(not(target_os = "macos"))]
async fn run_setup(_data_dir: &std::path::Path, _no_wait: bool) -> Result<()> {
    let report = deepseek_code_core::computer_use::new_session()
        .dispatch_tool("diagnostics", &json!({}))
        .await
        .map_err(|e| anyhow!("{e}"))?
        .value;

    let platform = report["platform"].as_str().unwrap_or("unknown");
    println!("Computer Use Setup ({platform})");
    println!("────────────────────────────────────────");

    if report["ready"] == true {
        println!("✓ Computer Use is ready on {platform}.");
    } else {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn cancelled() {
    if !crate::signals::received_signal() {
        crate::signals::interrupted().await;
    }
}

#[cfg(target_os = "macos")]
async fn managed_target(data_dir: &std::path::Path) -> Result<macos::Paths, macos::Report> {
    use deepseek_code_core::computer_use::ipc;
    let socket = ipc::default_socket_path();
    if std::env::var(ipc::SOCKET_ENV).is_ok_and(|v| !v.trim().is_empty()) {
        return Err(macos::Report::unmanaged(&socket, !ipc::is_force_local(),
            "Custom socket is read-only. Unset DEEPSEEK_CODE_CUA_SOCKET to manage the installed Helper.".into()).await);
    }
    match macos_helper_paths(data_dir) {
        Ok(paths) => Ok(paths),
        Err(err) => Err(macos::Report::unmanaged(&socket, false, err.to_string()).await),
    }
}

#[cfg(target_os = "macos")]
async fn run_setup(data_dir: &std::path::Path, no_wait: bool) -> Result<()> {
    println!("Computer Use Setup (macos)");
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let confirm = async {
        println!("Waiting for permissions (up to 120s). Have you granted the missing permissions and want to restart the Helper once if needed? [y/N]");
        // A pending terminal read must not hold Tokio shutdown open after timeout.
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let yes = std::io::stdin().read_line(&mut line).is_ok()
                && matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes");
            let _ = tx.send(yes);
        });
        rx.await.unwrap_or(false)
    };
    let report = match managed_target(data_dir).await {
        Ok(paths) => {
            paths
                .run_setup(&MacSystem, no_wait, interactive, confirm, cancelled())
                .await
        }
        Err(report) => report,
    };
    println!("{}: {}", report.state, report.next_step);
    Ok(())
}

#[cfg(unix)]
async fn run_helper(action: &CuaHelperCommands, data_dir: &std::path::Path) -> Result<()> {
    use deepseek_code_core::computer_use::ipc;

    match action {
        CuaHelperCommands::Serve { socket } => {
            let sock_path = socket
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(ipc::default_socket_path);
            let session = Arc::new(deepseek_code_core::computer_use::new_local_session());
            tokio::select! {
                result = ipc::serve_unix_socket(&sock_path, session) => result.map_err(|e| anyhow!("{e}")),
                _ = crate::signals::termination() => Ok(()),
            }
        }
        CuaHelperCommands::Status => {
            let report = helper_status(&ipc::default_socket_path()).await;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        #[cfg(target_os = "macos")]
        CuaHelperCommands::Ensure => {
            let report = match managed_target(data_dir).await {
                Ok(paths) => paths.ensure(&MacSystem, cancelled()).await,
                Err(report) => report,
            };
            println!("{}", serde_json::to_string(&report)?);
            // Reporting an anyhow error here would emit a second JSON result.
            crate::forward_exit(report.exit_code())
        }
        #[cfg(target_os = "macos")]
        CuaHelperCommands::Install { signing_identity } => {
            let paths = macos_helper_paths(data_dir)?;
            let exe = deepseek_code_core::executable::installed()?;
            let pid = paths
                .install(&MacSystem, &exe, signing_identity.as_deref(), cancelled())
                .await?;
            println!("Installed & verified {} (pid={pid})", paths.app.display());
            println!(
                "Run `dcl cua helper status` to check permissions; use `dcl cua setup` if needed."
            );
            Ok(())
        }
        #[cfg(target_os = "macos")]
        CuaHelperCommands::Stop => {
            macos_helper_paths(data_dir)?.stop(&MacSystem).await?;
            println!("Stopped ai.deepseek.code.computer-use helper.");
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        CuaHelperCommands::Install { .. } => {
            let _ = data_dir;
            Err(anyhow!(
                "`dcl cua helper install` is macOS-only; use `dcl cua helper serve` on Linux"
            ))
        }
        #[cfg(not(target_os = "macos"))]
        CuaHelperCommands::Stop => Err(anyhow!("`dcl cua helper stop` is macOS-only")),
    }
}

#[cfg(not(unix))]
async fn run_helper(_action: &CuaHelperCommands, _data_dir: &std::path::Path) -> Result<()> {
    Err(anyhow!(
        "dcl cua helper Unix socket daemon is only supported on Unix/macOS"
    ))
}

#[cfg(target_os = "macos")]
fn macos_helper_paths(data_dir: &std::path::Path) -> Result<macos::Paths> {
    use deepseek_code_core::computer_use::ipc;
    let home = dirs::home_dir().context("Cannot resolve the current user's home directory")?;
    let socket = data_dir.join("state/cua-helper.sock");
    if ipc::is_force_local() || ipc::default_socket_path() != socket {
        return Err(anyhow!(
            "Refusing to manage a forced-local session or a different socket; check DEEPSEEK_CODE_CUA_SOCKET and match DEEPSEEK_CODE_DATA_DIR to --data-dir"
        ));
    }
    Ok(macos::Paths::new(&home, socket, unsafe { libc::getuid() }))
}

#[cfg(target_os = "macos")]
struct MacSystem;

#[cfg(target_os = "macos")]
impl macos::System for MacSystem {
    async fn run(&self, tool: &str, args: &[&str]) -> Result<macos::Output> {
        let out = tokio::process::Command::new(tool)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output()
            .await?;
        Ok(macos::Output {
            code: out.status.code().unwrap_or(-1),
            text: format!(
                "{}\n{}",
                String::from_utf8(out.stdout)?,
                String::from_utf8(out.stderr)?
            ),
        })
    }

    fn alive(&self, pid: u32) -> Result<bool> {
        // Signal zero only checks existence. Never send a signal to a reused PID.
        if unsafe { libc::kill(pid.try_into()?, 0) } == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(err.into())
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
