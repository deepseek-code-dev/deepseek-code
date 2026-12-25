use super::{codex_account, codex_url, endpoint, messages_url, wire};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::process::{Command, Stdio};

pub struct Client {
    url: String,
    model: String,
    key: String,
    protocol: Protocol,
    official_codex: bool,
    /// OpenCode routes by session and refuses requests that name none.
    session: Option<String>,
    pub effort: Option<String>,
    pub max_tokens: Option<u32>,
    pub context_window: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Protocol {
    Chat,
    Responses,
    Codex,
    Anthropic,
    Gemini,
}

impl Client {
    pub fn new(
        base: &str,
        model: String,
        key: String,
        api: &str,
        builtin: Option<&str>,
        saved_endpoint: bool,
    ) -> Result<Self> {
        ensure!(!model.trim().is_empty(), "Empty model name");
        ensure!(
            key.bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\')),
            "Invalid API key characters"
        );
        let base = base.trim_end_matches('/');
        let official_codex = builtin == Some("openai-codex");
        let (protocol, url) = match api {
            "openai-completions" => {
                let suffix = if builtin.is_some()
                    || base.ends_with("/v1")
                    || base.ends_with("/chat/completions")
                {
                    "/chat/completions"
                } else {
                    "/v1/chat/completions"
                };
                (Protocol::Chat, endpoint(base, suffix))
            }
            "openai-responses" => (Protocol::Responses, endpoint(base, "/responses")),
            "openai-codex-responses" => (Protocol::Codex, codex_url(base, official_codex)),
            "anthropic-messages" => (Protocol::Anthropic, messages_url(base)),
            "google-generative-ai" => {
                let root = base
                    .split_once("://")
                    .is_some_and(|(_, rest)| !rest.contains('/'));
                let version = if root { "/v1beta" } else { "" };
                let url = format!("{base}{version}/models/{model}:generateContent");
                (Protocol::Gemini, url)
            }
            _ => bail!("Unsupported model protocol: {api}"),
        };
        let local = url
            .strip_prefix("http://")
            .and_then(|s| s.split_once('/'))
            .and_then(|(addr, _)| addr.parse::<std::net::SocketAddrV4>().ok())
            .is_some_and(|addr| {
                addr.ip().is_loopback()
                    && addr.port() != 0
                    && url.starts_with(&format!("http://{addr}/"))
            });
        ensure!(
            url.starts_with("https://") || (local && (key.is_empty() || saved_endpoint)),
            "Use HTTPS or a keyless loopback endpoint; local authentication requires a saved loopback provider"
        );
        ensure!(
            !url.contains(['?', '#', '@', '\\']) && !url.contains(char::is_whitespace),
            "Invalid provider URL"
        );
        let session = url.starts_with("https://opencode.ai/").then(|| {
            let id = std::hash::RandomState::new().build_hasher().finish();
            format!("dclite-{id:016x}")
        });
        Ok(Self {
            session,
            url,
            model,
            key,
            protocol,
            official_codex,
            effort: None,
            max_tokens: None,
            context_window: None,
        })
    }

    pub fn chat(&self, history: &[Value], tools: &[Value]) -> Result<Value> {
        let body = wire::request(
            self.protocol,
            &self.model,
            history,
            tools,
            self.effort.as_deref(),
            self.max_tokens,
        )?;
        // Feed both the header and the JSON via stdin, never via the process list.
        let mut config = String::new();
        if self.protocol == Protocol::Anthropic {
            config.push_str("header = \"anthropic-version: 2023-06-01\"\n");
            config.push_str(&format!("header = \"x-api-key: {}\"\n", self.key));
        } else if self.protocol == Protocol::Gemini && !self.key.is_empty() {
            config.push_str(&format!("header = \"x-goog-api-key: {}\"\n", self.key));
        } else if !self.key.is_empty() {
            config.push_str(&format!(
                "header = \"Authorization: Bearer {}\"\n",
                self.key
            ));
        }
        if let Some(session) = &self.session {
            config.push_str(&format!("header = \"x-opencode-session: {session}\"\n"));
        }
        if self.protocol == Protocol::Codex {
            config.push_str("header = \"OpenAI-Beta: responses=experimental\"\nheader = \"Accept: text/event-stream\"\n");
            match codex_account(&self.key) {
                Ok(id) => {
                    ensure!(
                        !id.is_empty()
                            && id
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                        "Invalid Codex account ID"
                    );
                    config.push_str(&format!("header = \"chatgpt-account-id: {id}\"\n"));
                }
                Err(e) if self.official_codex => return Err(e),
                Err(_) => {}
            }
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
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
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
        wire::choice(self.protocol, &response.stdout)
    }
}
