use super::{failure, BrowserFailure};
use anyhow::{bail, ensure, Context, Result};
use reqwest::{header, Client, Url};
use serde_json::{json, Value};
use std::{io::Read, process::Stdio, time::Duration};

#[derive(Clone)]
pub(crate) struct Backend {
    pub(super) base: String,
    pub(super) host_task: Option<i64>,
    pub(crate) typed_message: Option<String>,
    pub(super) timeout: Duration,
    client: Client,
}

/// Servers before 2026-12-22 report only the folder, `…/named/<profile>`.
pub(super) fn active_profile(task: &Value) -> Option<&str> {
    task["profile"].as_str().or_else(|| {
        let mut parts = task["profileDir"].as_str()?.rsplit(['/', '\\']);
        let name = parts.next()?;
        (parts.next()? == "named").then_some(name)
    })
}

impl Backend {
    pub(super) fn new(base: &str, host_task: Option<i64>) -> Result<Self> {
        let url = Url::parse(base.trim()).context("Invalid dsb endpoint")?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Expected a dsb HTTP(S) endpoint without credentials, query or fragment"
        );
        Ok(Self {
            base: url.as_str().trim_end_matches('/').to_owned(),
            host_task,
            typed_message: None,
            timeout: Duration::from_secs(905),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()?,
        })
    }

    pub(crate) fn discover() -> Result<Self> {
        fn env(key: &str) -> Option<String> {
            std::env::var(key).ok().filter(|s| !s.is_empty())
        }
        let task = super::host_task(env)
            .map(|s| super::binding::number(&Value::String(s)))
            .transpose()?;
        if let Some(base) = env("DSB_BASE_URL") {
            return Self::new(&base, task);
        }
        let config = dirs::home_dir()
            .map(|p| p.join(".dsb/config.json"))
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default();
        let base = endpoint(env("DSB_HOST"), env("DSB_PORT"), &config)?;
        Self::new(&base, task)
    }

    async fn health(&self, timeout: Duration) -> Result<()> {
        let reply = self.request("health", None, timeout).await?;
        ensure!(
            reply["ok"] == true && reply["data"]["name"] == "playwright-server",
            "Expected a healthy dsb playwright-server"
        );
        Ok(())
    }

    pub(crate) async fn reachable(&self) -> bool {
        self.health(Duration::from_millis(350)).await.is_ok()
    }

    pub(crate) async fn probe() -> Option<Self> {
        let backend = Self::discover().ok()?;
        backend.reachable().await.then_some(backend)
    }

    pub(super) async fn ensure_ready(&self) -> Result<()> {
        let timeout = Duration::from_secs(5);
        if let Err(error) = self.health(timeout).await {
            let enabled = std::env::var("DSB_AUTO_START").unwrap_or_default();
            if !local_start_allowed(&self.base, &enabled)
                || !error
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(reqwest::Error::is_connect)
            {
                bail!("dsb health failed; no script sent: {error}");
            }
            // Only the CLI knows how to locate the configured jar, launch it and
            // wait for its PID. Never run it during discovery or retry a POST.
            static START: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
            let _guard = START.lock().await;
            if !self.reachable().await {
                start_local(&self.base).await?;
                self.health(timeout)
                    .await
                    .context("dsb did not become ready; no script sent")?;
            }
        }
        Ok(())
    }

    pub(super) async fn task_active(&self, id: i64) -> Result<bool> {
        self.task_matches(id, None).await
    }

    pub(super) async fn task_matches(&self, id: i64, profile: Option<&str>) -> Result<bool> {
        // A transient server error during discovery must not cause a second start or script.
        let tasks = || self.request("tasks", None, Duration::from_secs(10));
        let mut reply = tasks().await;
        if reply.as_ref().is_err_and(|error| {
            error
                .downcast_ref::<reqwest::Error>()
                .and_then(reqwest::Error::status)
                .is_some_and(|status| status.is_server_error())
        }) {
            tokio::time::sleep(Duration::from_millis(150)).await;
            reply = tasks().await;
        }
        let reply = reply.context("Cannot verify dsb task; no script sent")?;
        let data = &reply["data"];
        let tasks = data["tasks"]
            .as_array()
            .filter(|_| reply["ok"] == true)
            .context("Invalid dsb task list; no script sent")?;
        for task in tasks {
            if super::binding::number(&task["id"])? == id {
                if let Some(profile) = profile {
                    ensure!(active_profile(task) == Some(profile),
                        "Active browser profile differs or cannot be verified. No script sent; the page was not closed.");
                }
                return Ok(true);
            }
        }
        if !data["launching"].is_null() {
            return Err(failure(
                Some(BrowserFailure::Busy),
                "dsb is already launching a browser; no script sent",
            ));
        }
        Ok(false)
    }

    pub(super) async fn command(
        &self,
        id: i64,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let body =
            json!({"id":id.to_string(),"method":method,"params":params,"responseMode":"compact"});
        self.request("command", Some(body), timeout).await.map_err(|e| {
            let unsent = e.downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_connect() || e.is_builder());
            failure(
                (method == "run_script" && !unsent).then_some(BrowserFailure::OutcomeUnknown),
                format!("Browser task {id} {method}: {e:#}; outcome unknown, inspect state before replay"),
            )
        })
    }

    async fn request(&self, path: &str, body: Option<Value>, timeout: Duration) -> Result<Value> {
        let limit = if path == "health" {
            16 * 1024
        } else {
            16 * 1024 * 1024
        };
        let url = format!("{}/playwright/{path}", self.base);
        let request = match body {
            Some(body) => {
                let mut request = self.client.post(url).json(&body);
                if let Ok(token) = std::env::var("DSB_SERVER_TOKEN") {
                    if !token.is_empty() {
                        request = request.bearer_auth(token);
                    }
                }
                request
            }
            None => self.client.get(url),
        };
        let mut response = crate::foreground::send(
            request
                .timeout(timeout)
                .header(header::ACCEPT_ENCODING, "gzip"),
        )
        .await?
        .error_for_status()?;
        ensure!(
            response.status().is_success(),
            "Unexpected dsb HTTP status {}",
            response.status()
        );
        let gzip = match response
            .headers()
            .get(header::CONTENT_ENCODING)
            .map(|v| v.to_str())
            .transpose()?
        {
            Some("gzip") => true,
            Some("identity") | None => false,
            _ => bail!("Unsupported dsb content encoding"),
        };
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= limit,
                "dsb response exceeds {limit} bytes"
            );
            bytes.extend_from_slice(&chunk);
        }
        if gzip {
            let mut decoded = Vec::new();
            flate2::read::GzDecoder::new(bytes.as_slice())
                .take(limit as u64 + 1)
                .read_to_end(&mut decoded)?;
            ensure!(
                decoded.len() <= limit,
                "Decoded dsb response exceeds {limit} bytes"
            );
            bytes = decoded;
        }
        Ok(serde_json::from_slice(&bytes).context("Invalid dsb JSON")?)
    }
}

pub(super) fn local_start_allowed(base: &str, enabled: &str) -> bool {
    !matches!(
        enabled.trim().to_ascii_lowercase().as_str(),
        "0" | "off" | "no" | "false"
    ) && Url::parse(base).is_ok_and(|url| {
        url.scheme() == "http"
            && url.path() == "/"
            && url.port() != Some(0)
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    })
}

async fn start_local(base: &str) -> Result<()> {
    // Do not resolve a dsb executable or a fallback backend jar from the project cwd.
    let executable = std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(if cfg!(windows) { "dsb.exe" } else { "dsb" }))
                .find(|file| file.is_file())
        })
        .context("Local dsb is offline; install dsb on PATH or start the backend externally")?;
    let mut command = tokio::process::Command::new(&executable);
    command
        .current_dir(executable.parent().unwrap())
        .args(["--base-url", base, "--no-record", "health"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(super::super::bash_process::detached_flags(true));
    let child = crate::foreground::launch(|| command.spawn());
    #[cfg(windows)]
    let child = match child {
        // An outer Job may reject breakaway. No process was created, so it is
        // safe to launch the health helper inside that Job instead.
        Err(e) if e.raw_os_error() == Some(5) => {
            tracing::debug!(%e, "Launching dsb within the host Job instead of detaching");
            command.creation_flags(super::super::bash_process::detached_flags(false));
            crate::foreground::launch(|| command.spawn())
        }
        other => other,
    };
    let child = child.context("Launching dsb health; no script sent")?;
    let result = tokio::time::timeout(Duration::from_secs(105), child.wait_with_output())
        .await
        .context("Timed out waiting for local dsb; no script sent")??;
    ensure!(
        result.status.success(),
        "Local dsb startup failed ({}); no script sent: {}",
        result.status,
        String::from_utf8_lossy(&result.stderr)
            .chars()
            .take(1200)
            .collect::<String>()
    );
    Ok(())
}

pub(super) fn endpoint(
    host: Option<String>,
    port: Option<String>,
    config: &Value,
) -> Result<String> {
    let configured = config["port"].as_u64().filter(|&p| p != 0).unwrap_or(10049);
    let port = match port.map(|s| s.parse::<u16>()) {
        Some(Ok(p)) => p,
        Some(Err(e)) if host.is_none() => return Err(e).context("Invalid DSB_PORT"),
        _ => u16::try_from(configured).context("Invalid configured dsb port")?,
    };
    let host = host
        .as_deref()
        .or(config["host"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("localhost");
    ensure!(
        !host.contains(['/', '@', '?', '#', '\\']),
        "Invalid dsb host"
    );
    Ok(if host.contains(':') && !host.starts_with('[') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    })
}
