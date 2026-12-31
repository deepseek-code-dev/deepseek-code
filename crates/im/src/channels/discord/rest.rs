use crate::{ImError, ImResult};
use reqwest::{header, Client, Method, RequestBuilder, StatusCode};
use serde_json::Value;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{sleep_until, Instant};

pub(super) struct Api {
    client: Client,
    pub(super) base: String,
    global_reset: Mutex<Option<Instant>>,
}

impl Api {
    pub(super) fn new() -> ImResult<Self> {
        let client = Client::builder()
            .user_agent(concat!(
                "DiscordBot (https://deepseek-code.dev, ",
                env!("CARGO_PKG_VERSION"),
                ")"
            ))
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| ImError::Transport("Discord client initialization failed".into()))?;
        Ok(Self {
            client,
            base: "https://discord.com/api/v10".into(),
            global_reset: Mutex::default(),
        })
    }

    // Rebuild multipart bodies only on explicit refusal. Never replay a POST on an
    // uncertain transport failure. URLs can contain interaction tokens, so only
    // report numeric status codes, never the request, error object or response.
    pub(super) async fn request(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: impl Fn(RequestBuilder) -> RequestBuilder,
    ) -> ImResult<Value> {
        let mut auth = None;
        if let Some(token) = token {
            if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(ImError::AuthRequired("Invalid Discord Bot Token".into()));
            }
            let mut value = header::HeaderValue::from_str(&format!("Bot {token}"))
                .map_err(|_| ImError::AuthRequired("Invalid Discord Bot Token".into()))?;
            value.set_sensitive(true);
            auth = Some(value);
        }
        for attempt in 0..=3 {
            let mut req = self
                .client
                .request(method.clone(), format!("{}{path}", self.base));
            if let Some(value) = &auth {
                loop {
                    let until = *self.global_reset.lock().await;
                    let Some(until) = until.filter(|t| *t > Instant::now()) else {
                        break;
                    };
                    sleep_until(until).await;
                }
                req = req.header(header::AUTHORIZATION, value.clone());
            }
            let response = body(req)
                .send()
                .await
                .map_err(|_| ImError::Transport("Discord request failed".into()))?;
            let status = response.status();
            match status {
                StatusCode::TOO_MANY_REQUESTS => {
                    let header = response
                        .headers()
                        .get(header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<f64>().ok());
                    let data = response.json::<Value>().await.unwrap_or_default();
                    let delay = data["retry_after"].as_f64().or(header).unwrap_or(1.0);
                    if !(0.0..=60.0).contains(&delay) {
                        break;
                    }
                    let until = Instant::now() + Duration::from_secs_f64(delay.max(0.01));
                    if data["global"] == true && auth.is_some() {
                        let mut reset = self.global_reset.lock().await;
                        *reset = (*reset).max(Some(until));
                    }
                    if attempt == 3 {
                        break;
                    }
                    sleep_until(until).await;
                }
                StatusCode::UNAUTHORIZED => {
                    return Err(ImError::AuthRequired("Discord HTTP 401".into()))
                }
                StatusCode::NO_CONTENT => return Ok(Value::Null),
                s if s.is_success() => {
                    return response
                        .json()
                        .await
                        .map_err(|_| ImError::Protocol("Discord returned invalid JSON".into()))
                }
                _ => return Err(ImError::HttpStatus(status.as_u16())),
            }
        }
        Err(ImError::HttpStatus(429))
    }
}
