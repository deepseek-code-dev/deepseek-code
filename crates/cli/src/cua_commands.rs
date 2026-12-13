//! CLI entrypoint for DeepSeek Code's cross-platform Rust Computer Use engine
//! (`dcl cua mcp` stdio MCP server and `dcl cua call <tool>`).

use crate::args::{CuaCommands, CuaHelperCommands};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(target_os = "macos")]
mod macos;

pub async fn run(action: &CuaCommands, data_dir: &std::path::Path) -> Result<()> {
    use deepseek_code_core::computer_use::new_session;
    match action {
        CuaCommands::Mcp => {
            deepseek_code_core::computer_use::mcp::run_stdio_server(&new_session())
                .await
                .context("CUA stdio MCP server failed")?;
            Ok(())
        }
        CuaCommands::Setup { no_wait } => run_setup(&new_session(), *no_wait).await,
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

async fn run_setup(
    session: &deepseek_code_core::computer_use::CuaSession,
    no_wait: bool,
) -> Result<()> {
    let report = session
        .dispatch_tool("diagnostics", &json!({}))
        .await
        .map_err(|e| anyhow!("{e}"))?
        .value;

    let platform = report["platform"].as_str().unwrap_or("unknown");
    println!("Computer Use Setup ({platform})");
    println!("────────────────────────────────────────");

    if platform != "macos" {
        if report["ready"].as_bool() == Some(true) {
            println!("✓ Computer Use is ready on {platform}.");
        } else {
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        return Ok(());
    }

    let via_helper = report["via_helper"].as_bool() == Some(true);
    if via_helper {
        println!(
            "  Helper: DeepSeek Computer Use.app (connected, pid={})",
            report["helper_pid"].as_u64().unwrap_or(0)
        );
    }

    let in_ssh = std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
    if in_ssh && !via_helper {
        println!("! Detected SSH session without the Aqua Helper App running.");
        println!("  Run `dcl cua helper install` once so `DeepSeek Computer Use.app` holds macOS TCC");
        println!("  permissions in the Aqua GUI session and serves all terminals & SSH over Unix socket.");
        println!();
    }

    let print_status = |r: &Value| {
        let ax = r["accessibility_trusted"].as_bool().unwrap_or(false);
        let sr = r["screen_recording_granted"].as_bool().unwrap_or(false);
        let locked = r["screen_locked"].as_bool().unwrap_or(false);
        println!(
            "  1. Accessibility (UI tree & input):   {}",
            if ax { "Done ✓" } else { "Required" }
        );
        println!(
            "  2. Screen Recording (screenshots):    {}",
            if sr { "Done ✓" } else { "Required" }
        );
        println!(
            "  3. Console session unlocked:          {}",
            if !locked { "Done ✓" } else { "Locked (unlock macOS desktop)" }
        );
        (ax, sr, locked)
    };

    let (ax, sr, locked) = print_status(&report);
    if ax && sr && !locked {
        println!("\n✓ Computer Use is ready!");
        return Ok(());
    }

    if !ax {
        println!("\nOpening System Settings -> Privacy & Security -> Accessibility...");
        if via_helper {
            println!("  Enable `DeepSeek Computer Use` in the list (~/Applications/DeepSeek Computer Use.app).");
        } else {
            println!("  Enable your terminal app (e.g. Terminal / iTerm2 / Cursor / VS Code) in the list.");
        }
        let _ = session
            .dispatch_tool("request_permission", &json!({ "kind": "accessibility" }))
            .await;
    } else if !sr {
        println!("\nRequesting Screen Recording permission...");
        if via_helper {
            println!("  Allow `DeepSeek Computer Use` in the macOS prompt / System Settings.");
        } else {
            println!("  Enable your terminal app, then fully quit (Cmd+Q) and reopen the terminal.");
        }
        let _ = session
            .dispatch_tool("request_permission", &json!({ "kind": "screen_recording" }))
            .await;
    }

    if no_wait || (in_ssh && !via_helper) || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Ok(());
    }

    println!("\nWaiting for permissions to become active (Ctrl+C to exit)...");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let mut opened_sr = !ax; // only auto-open SR once AX flips to true
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let current = match session.dispatch_tool("diagnostics", &json!({})).await {
            Ok(res) => res.value,
            Err(_) => continue,
        };
        let cur_ax = current["accessibility_trusted"].as_bool().unwrap_or(false);
        let cur_sr = current["screen_recording_granted"].as_bool().unwrap_or(false);
        let cur_locked = current["screen_locked"].as_bool().unwrap_or(false);
        if cur_ax && !cur_sr && opened_sr {
            opened_sr = false;
            println!("✓ Accessibility granted! Now requesting Screen Recording permission...");
            let _ = session
                .dispatch_tool("request_permission", &json!({ "kind": "screen_recording" }))
                .await;
        }
        if cur_ax && cur_sr && !cur_locked {
            println!("\n✓ All permissions granted and desktop unlocked. Computer Use is ready!");
            return Ok(());
        }
    }

    println!("\nTimed out waiting. Re-run `dcl cua setup` after granting permissions (restart terminal after enabling Screen Recording).");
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
            ipc::serve_unix_socket(&sock_path, session)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            Ok(())
        }
        CuaHelperCommands::Status => {
            let report = helper_status(&ipc::default_socket_path()).await;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        #[cfg(target_os = "macos")]
        CuaHelperCommands::Install { signing_identity } => {
            let paths = macos_helper_paths(data_dir)?;
            let exe = deepseek_code_core::executable::installed()?;
            let cancelled = async {
                if !crate::signals::received_signal() {
                    crate::signals::interrupted().await;
                }
            };
            let pid = paths
                .install(&MacSystem, &exe, signing_identity.as_deref(), cancelled)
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

#[cfg(unix)]
async fn helper_status(path: &std::path::Path) -> Value {
    use deepseek_code_core::computer_use::ipc::{probe_helper, ProbeError};

    let probe = probe_helper(path).await;
    let mut out = json!({"running": probe.ping.is_some(), "socket": path.display().to_string()});
    if let Some(ping) = probe.ping {
        out["ping"] = ping;
        out["diagnostics"] = Value::Null;
    }
    match probe.result {
        Ok(info) => {
            out["compatibility"] = json!(if info.legacy { "legacy" } else { "current" });
            out["capabilities"] = if info.element_query {
                json!(["element_query"])
            } else {
                json!([])
            };
            out["diagnostics"] = json!(info.diagnostics);
        }
        Err(err) => {
            out["compatibility"] = if matches!(err, ProbeError::UnsupportedProtocol(_)) {
                json!("incompatible")
            } else {
                json!("unknown")
            };
            out["reason"] = json!(err.reason());
            out["error"] = json!(err.to_string());
            if err.is_absent() {
                out["hint"] = json!("Run `dcl cua helper install` on macOS to install and start DeepSeek Computer Use.app");
            }
        }
    }
    out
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
