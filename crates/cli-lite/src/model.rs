use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::env;
use std::io::Write;
use std::process::{Command, Stdio};

pub struct Client {
    url: String,
    model: String,
    key: String,
}

impl Client {
    pub fn from_env() -> Result<Self> {
        let url = env::var("DCL_LITE_URL").context("Set DCL_LITE_URL")?;
        let model = env::var("DCL_LITE_MODEL").context("Set DCL_LITE_MODEL")?;
        let key = env::var("DCL_LITE_API_KEY").unwrap_or_default();
        ensure!(!model.trim().is_empty(), "Empty model name");
        ensure!(
            key.bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\')),
            "Invalid API key characters"
        );
        let local = url
            .strip_prefix("http://")
            .and_then(|s| s.split_once('/'))
            .and_then(|(addr, _)| addr.parse::<std::net::SocketAddrV4>().ok())
            .is_some_and(|addr| addr.ip().is_loopback());
        ensure!(
            url.starts_with("https://") || (local && key.is_empty()),
            "Use HTTPS or a keyless http://127.0.0.1:PORT/ endpoint"
        );
        Ok(Self { url, model, key })
    }

    pub fn chat(&self, history: &[Value], tools: &[Value]) -> Result<Value> {
        let body = json!({"model":self.model, "messages":history, "tools":tools, "stream":false});
        // Feed both the header and the JSON via stdin, never via the process list.
        let mut config = String::new();
        if !self.key.is_empty() {
            config.push_str(&format!(
                "header = \"Authorization: Bearer {}\"\n",
                self.key
            ));
        }
        config.push_str(&format!(
            "data-binary = {}\n",
            serde_json::to_string(&body.to_string())?
        ));
        let mut curl = Command::new("curl");
        curl.args([
            "-q",
            "--silent",
            "--fail",
            "--globoff",
            "--max-time",
            "90",
            "--max-filesize",
            "262144",
            "--header",
            "Content-Type: application/json",
            "--config",
            "-",
            "--url",
            &self.url,
        ])
        .env_remove("DCL_LITE_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        if self.url.starts_with("http://") {
            curl.args(["--noproxy", "*"]);
        }
        let mut child = curl.spawn().context("Cannot start curl")?;
        let sent = child.stdin.take().unwrap().write_all(config.as_bytes());
        let response = child.wait_with_output()?;
        ensure!(
            response.status.success(),
            "Model request failed: curl {}",
            response.status
        );
        sent?;
        let mut body: Value =
            serde_json::from_slice(&response.stdout).context("Invalid model JSON")?;
        body.get_mut("choices")
            .and_then(|v| v.get_mut(0))
            .map(Value::take)
            .context("No model choice")
    }
}
