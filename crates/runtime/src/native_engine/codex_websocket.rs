//! Responses WebSockets v2. Only the opener knows about the upgrade: downstream
//! sees an ordinary checked HTTP response and the existing Responses SSE events.
use super::{
    provider_manager::ResolvedProvider, request_options::RequestOptions, request_recording::Attempt,
};
use anyhow::Result;
use futures::{SinkExt, StreamExt};
use hyper_util::client::{
    legacy::connect::{proxy::Tunnel, HttpConnector},
    proxy::matcher::{Intercept, Matcher},
};
use reqwest::{header, Request, Response, ResponseBuilderExt, Url};
use responses_codec::{
    handshake::{client::generate_key, derive_accept_key},
    protocol::{DeflateConfig, Role, WebSocketConfig},
    Message,
};
use responses_ws::WebSocketStream;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::oneshot,
    time::{timeout, timeout_at, Instant},
};

mod capability;
use capability::{Endpoint, Probe};

pub(super) const MAX_MESSAGE: usize = 64 * 1024 * 1024;
// Allow the proxy's 30-second first-event deadline to send its decline.
const FIRST_EVENT: Duration = Duration::from_millis(30_500);
const KEEP_ALIVE: Duration = Duration::from_secs(300);
// Leave room for an in-flight response before the upstream's one-hour cutoff.
const MAX_CONNECTION_AGE: Duration = Duration::from_secs(55 * 60);
type Socket = WebSocketStream<reqwest::Upgraded>;
const DEFLATE_OFFER: &str = "permessage-deflate; client_no_context_takeover";

#[derive(Clone)]
pub(super) struct Framed;

struct Previous {
    body: Value,
    id: String,
    output: Vec<Value>,
}

impl Previous {
    fn encrypts_reasoning(&self, next: &Value) -> bool {
        self.output
            .iter()
            .chain(next["input"].as_array().into_iter().flatten())
            .any(|item| reasoning(item) == Some(true))
    }

    fn delta<'a>(&self, next: &'a Value) -> std::result::Result<&'a [Value], &'static str> {
        let old = self.body.as_object().ok_or("invalid_body")?;
        let new = next.as_object().ok_or("invalid_body")?;
        for key in old.keys().chain(new.keys()) {
            if key != "input" && old.get(key) != new.get(key) {
                return Err(match key.as_str() {
                    "tools" => "tools_changed",
                    "instructions" => "instructions_changed",
                    _ => "properties_changed",
                });
            }
        }
        let before = self.body["input"].as_array().ok_or("invalid_input")?;
        let input = next["input"].as_array().ok_or("invalid_input")?;
        let rest = input
            .strip_prefix(before.as_slice())
            .ok_or("input_changed")?;
        if rest.len() < self.output.len()
            || !self
                .output
                .iter()
                .zip(rest)
                .all(|(item, replay)| same_output(item, replay))
        {
            return Err("output_changed");
        }
        Ok(&rest[self.output.len()..])
    }
}

/// Borrow the unchanged properties (including large tool definitions) and the
/// input slice. Neither a delta nor a reset needs a second copy of the history.
#[derive(serde::Serialize)]
struct Create<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(flatten)]
    properties: std::collections::BTreeMap<&'a str, &'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_response_id: Option<&'a str>,
    input: &'a [Value],
}

impl<'a> Create<'a> {
    fn new(
        body: &'a Value,
        previous: Option<&'a Previous>,
        reason: &'static str,
    ) -> (Self, Option<&'static str>) {
        let properties = body
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "stream" | "input" | "type" | "previous_response_id"
                )
            })
            .map(|(k, value)| (k.as_str(), value))
            .collect();
        let (input, previous_response_id, full_reason) = match previous
            .ok_or(reason)
            .and_then(|prev| {
                if prev.encrypts_reasoning(body) && holds_plain_reasoning(body) {
                    Err("foreign reasoning")
                } else {
                    Ok(prev)
                }
            })
            .and_then(|prev| prev.delta(body).map(|delta| (delta, prev.id.as_str())))
        {
            Ok((delta, id)) => (delta, Some(id), None),
            Err(why) => (
                body["input"].as_array().unwrap().as_slice(),
                None,
                Some(why),
            ),
        };
        (
            Self {
                kind: "response.create",
                properties,
                previous_response_id,
                input,
            },
            full_reason,
        )
    }
}

/// A model that encrypts its reasoning gets another model's reasoning as plain
/// text. Its server accepts that in a full request but cannot continue from it.
/// Models such as DeepSeek write all reasoning as plain text and can continue.
fn holds_plain_reasoning(body: &Value) -> bool {
    body["input"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| reasoning(item) == Some(false)))
}

/// Whether a reasoning item is encrypted; `None` for other items.
fn reasoning(item: &Value) -> Option<bool> {
    (item["type"] == "reasoning").then(|| {
        item["encrypted_content"]
            .as_str()
            .is_some_and(|content| !content.is_empty())
    })
}

fn same_output(item: &Value, replay: &Value) -> bool {
    if item == replay {
        return true;
    }
    // A rebuilt generic tool row can omit the server's item id and completed
    // marker. Never ignore a different id, call_id, argument string, opaque
    // reasoning, or an unknown field. Native replay normally needs no changes.
    if item["type"] != "function_call" || !item["call_id"].is_string() {
        return false;
    }
    let mut normalized = item.clone();
    let fields = normalized.as_object_mut().unwrap();
    if replay.get("id").is_none() {
        fields.remove("id");
    }
    if replay.get("status").is_none() && item["status"] == "completed" {
        fields.remove("status");
    }
    &normalized == replay
}

struct Connection {
    id: uuid::Uuid,
    socket: Socket,
    opened_at: tokio::time::Instant,
    previous: Option<Previous>,
}

#[derive(PartialEq, Eq)]
struct Key {
    url: Url,
    provider: String,
    model: String,
    credential: [u8; 32],
    generation: Option<u64>,
    compression: bool,
}

impl Key {
    fn new(request: &Request, provider: &ResolvedProvider, compression: bool) -> Self {
        let mut hash = Sha256::new();
        for name in [
            "authorization",
            "chatgpt-account-id",
            "cf-aig-authorization",
            "api-key",
        ] {
            if let Some(value) = request.headers().get(name) {
                hash.update(name);
                hash.update(value.as_bytes());
                hash.update([0]);
            }
        }
        Self {
            url: request.url().clone(),
            provider: provider.provider.id.clone(),
            model: provider.model.id.clone(),
            credential: hash.finalize().into(),
            generation: provider.binding_snapshot().map(|state| state.generation),
            compression,
        }
    }
}

struct Parked {
    key: Key,
    checkout: oneshot::Sender<oneshot::Sender<Connection>>,
    id: uuid::Uuid,
    opened: Instant,
    parked: Instant,
    // The socket task can end long before the next request. Keep only the
    // classification and numeric close code, never the peer's free-form text.
    closed: oneshot::Receiver<(&'static str, Option<u16>, Instant)>,
}

#[derive(Default)]
struct Session {
    // Two losses after acceptance cool down this session only. They are not
    // evidence that another session cannot use the same endpoint.
    loss: Option<(Endpoint, Instant, bool)>,
    idle: Option<Parked>,
    reconnect: Option<&'static str>,
}

/// Owned by the live CLI binding (or the request options for an unbound
/// executor). An idle task owns no pool reference: dropping the last session
/// handle drops its checkout sender and immediately wakes that task.
#[derive(Default)]
pub(super) struct Pool {
    sessions: Mutex<HashMap<String, Session>>,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ResponsesPool")
    }
}

pub(super) struct Turn(Arc<Pool>, Option<String>);

impl Turn {
    pub(super) fn new(options: &RequestOptions) -> Self {
        Self(options.codex_pool.clone(), options.session_id.clone())
    }

    pub(super) fn completed(&mut self) {
        self.1 = None;
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // During a model read the response owns the socket. A cancellation
        // during a tool instead has to discard the already parked connection.
        if let Some(id) = &self.1 {
            if let Some(session) = self.0.sessions.lock().unwrap().get_mut(id) {
                if session.idle.take().is_some() {
                    session.reconnect = Some("turn_cancelled");
                }
            }
        }
    }
}

impl Pool {
    fn lost(&self, id: &str, key: &Key, reason: &'static str) {
        let endpoint = capability::endpoint(&key.url, &key.model);
        if let Some(session) = self.sessions.lock().unwrap().get_mut(id) {
            session.reconnect = Some(reason);
            let repeat = session
                .loss
                .is_some_and(|(previous, until, _)| previous == endpoint && until > Instant::now());
            session.loss = Some((endpoint, Instant::now() + capability::TTL, repeat));
        }
    }

    pub(super) fn end(&self, id: &str) {
        self.sessions.lock().unwrap().remove(id);
    }

    fn park(&self, id: String, key: Key, mut connection: Connection) {
        let (tx, mut checkout) = oneshot::channel::<oneshot::Sender<Connection>>();
        let mut sessions = self.sessions.lock().unwrap();
        let Some(session) = sessions.get_mut(&id) else {
            return;
        };
        let (report, closed) = oneshot::channel();
        let parked = Instant::now();
        session.reconnect = None;
        session.idle = Some(Parked {
            key,
            checkout: tx,
            id: connection.id,
            opened: connection.opened_at,
            parked,
            closed,
        });
        let expires = parked + KEEP_ALIVE;
        tokio::spawn(async move {
            let (reason, code) = loop {
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(expires) => break ("idle_timeout", None),
                    result = &mut checkout => {
                        if let Ok(reply) = result {
                            let _ = reply.send(connection);
                            return;
                        }
                        break ("checkout_cancelled", None);
                    }
                    frame = connection.socket.next() => match frame {
                        Some(Ok(Message::Ping(_))) => {
                            if connection.socket.flush().await.is_err() { break ("idle_pong_failed", None); }
                        }
                        Some(Ok(Message::Pong(_))) => (),
                        Some(Ok(Message::Close(frame))) => break ("server_close", frame.map(|f| u16::from(f.code))),
                        Some(Ok(_)) => break ("idle_unsolicited_frame", None),
                        Some(Err(responses_codec::Error::Protocol(responses_codec::error::ProtocolError::ResetWithoutClosingHandshake))) | None => break ("idle_eof", None),
                        Some(Err(_)) => break ("idle_socket_error", None),
                    }
                }
            };
            let _ = report.send((reason, code, Instant::now()));
            drop(checkout);
            let _ = connection.socket.close(None).await;
        });
    }
}

enum Open {
    Connected(Box<Connection>),
    Rejected(Response),
    Fallback,
}

// A 404 for the upgrade route permits POST, a 404 for the model does not.
fn model_rejection(body: &[u8]) -> bool {
    let Ok(event) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let detail = error(&event);
    detail["param"] == "model"
        || detail["code"]
            .as_str()
            .is_some_and(|code| code.contains("model"))
        || detail["type"]
            .as_str()
            .is_some_and(|kind| kind.starts_with("model_"))
}

fn negotiated(headers: &header::HeaderMap, offered: bool) -> Result<Option<DeflateConfig>> {
    let mut answers = headers.get_all(header::SEC_WEBSOCKET_EXTENSIONS).iter();
    let Some(answer) = answers.next() else {
        return Ok(None);
    };
    anyhow::ensure!(offered && answers.next().is_none(), "unexpected extension");
    let mut parts = answer.to_str()?.split(';').map(str::trim);
    anyhow::ensure!(
        parts.next() == Some("permessage-deflate"),
        "unknown extension"
    );
    let (mut client, mut server) = (false, false);
    for parameter in parts {
        match parameter {
            "client_no_context_takeover" if !client => client = true,
            "server_no_context_takeover" if !server => server = true,
            _ => anyhow::bail!("unsupported or duplicate compression parameter"),
        }
    }
    Ok(Some(DeflateConfig {
        // Never reuse a dictionary across requests, even if the peer allows it.
        compress_no_context_takeover: true,
        decompress_no_context_takeover: server,
        level: 1,
        ..Default::default()
    }))
}

/// The HTTP proxy for a plain-text endpoint. reqwest forwards such requests instead
/// of opening a tunnel, and a forwarded upgrade rarely survives. For TLS endpoints
/// and SOCKS proxies, reqwest tunnels by itself.
fn plain_http_proxy(url: &Url) -> Option<Intercept> {
    if url.scheme() != "http" {
        return None;
    }
    Matcher::from_system()
        .intercept(&url.as_str().parse().ok()?)
        .filter(|proxy| matches!(proxy.uri().scheme_str(), Some("http" | "https")))
}

/// Sends the upgrade request through a tunnel opened with CONNECT.
async fn send_tunneled(request: Request, proxy: Intercept) -> Result<Response> {
    use tower_service::Service;
    let url = request.url().clone();
    let host = url.host_str().unwrap_or_default();
    let port = url.port_or_known_default().unwrap_or(80);
    // Only an `http://` proxy is accepted here, so credentials in an `https://`
    // one are never sent in the clear; the caller falls back to HTTP.
    let mut tunnel = Tunnel::new(proxy.uri().clone(), HttpConnector::new());
    if let Some(auth) = proxy.basic_auth() {
        tunnel = tunnel.with_auth(auth.clone());
    }
    std::future::poll_fn(|cx| tunnel.poll_ready(cx)).await?;
    let io = tunnel
        .call(format!("http://{host}:{port}").parse()?)
        .await?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await?;
    tokio::spawn(connection.with_upgrades());
    let mut request = axum::http::Request::<reqwest::Body>::try_from(request)?;
    let path = request.uri().path_and_query().cloned();
    *request.uri_mut() = path.map_or_else(Default::default, Into::into);
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    request
        .headers_mut()
        .insert(header::HOST, authority.parse()?);
    let mut response = sender.send_request(request).await?.map(reqwest::Body::wrap);
    let (with_url, ()) = axum::http::Response::builder()
        .url(url)
        .body(())?
        .into_parts();
    response.extensions_mut().extend(with_url.extensions);
    Ok(response.into())
}

async fn upgrade(request: &Request, compression: bool) -> Result<Open> {
    // Choose the frame codec only after the 101. Hyper preserves any frames
    // already received together with the handshake when transferring the IO.
    let client = reqwest::Client::builder()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .build()?;
    let key = generate_key();
    let mut get = client
        .get(request.url().clone())
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, &key)
        .header("openai-beta", "responses_websockets=2026-02-06");
    if compression {
        get = get.header(header::SEC_WEBSOCKET_EXTENSIONS, DEFLATE_OFFER);
    }
    for (name, value) in request.headers() {
        if !name.as_str().starts_with("sec-websocket-")
            && !matches!(
                name.as_str(),
                "host"
                    | "content-length"
                    | "content-type"
                    | "accept-encoding"
                    | "openai-beta"
                    | "connection"
                    | "upgrade"
                    | "transfer-encoding"
            )
        {
            get = get.header(name, value);
        }
    }
    let mut response = match plain_http_proxy(request.url()) {
        Some(proxy) => send_tunneled(get.build()?, proxy).await?,
        None => get.send().await?,
    };
    if matches!(response.status().as_u16(), 401 | 402 | 403 | 429) {
        return Ok(Open::Rejected(response));
    }
    if response.status() != 101 {
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if body.len() + chunk.len() > 64 * 1024 {
                return Ok(Open::Fallback);
            }
            body.extend_from_slice(&chunk);
        }
        if !model_rejection(&body) {
            return Ok(Open::Fallback);
        }
        let mut builder = axum::http::Response::builder()
            .status(response.status())
            .url(request.url().clone());
        *builder.headers_mut().unwrap() = response.headers().clone();
        return Ok(Open::Rejected(builder.body(body)?.into()));
    }
    let headers = response.headers();
    let upgrade_connection = headers.get_all(header::CONNECTION).iter().any(|v| {
        v.to_str().is_ok_and(|s| {
            s.split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
        })
    });
    anyhow::ensure!(
        upgrade_connection
            && headers
                .get(header::UPGRADE)
                .is_some_and(|h| h.as_bytes().eq_ignore_ascii_case(b"websocket"))
            && headers.get_all(header::SEC_WEBSOCKET_ACCEPT).iter().count() == 1
            && headers[header::SEC_WEBSOCKET_ACCEPT] == derive_accept_key(key.as_bytes())
            && !headers.contains_key(header::SEC_WEBSOCKET_PROTOCOL),
        "invalid Responses WebSocket upgrade"
    );
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE))
        .deflate(negotiated(headers, compression)?);
    let socket =
        Socket::from_raw_socket(response.upgrade().await?, Role::Client, Some(config)).await;
    Ok(Open::Connected(Box::new(Connection {
        id: uuid::Uuid::new_v4(),
        socket,
        opened_at: Instant::now(),
        previous: None,
    })))
}

async fn connect(request: &Request, deadline: Instant, compression: bool) -> Open {
    match timeout_at(deadline, upgrade(request, compression)).await {
        Ok(Ok(open)) => open,
        _ => Open::Fallback,
    }
}

fn error(event: &Value) -> &Value {
    event
        .get("error")
        .filter(|e| !e.is_null())
        .or_else(|| event.pointer("/response/error"))
        .unwrap_or(event)
}

fn rejected(url: &Url, event: &Value, status: u16) -> Response {
    let mut builder = axum::http::Response::builder()
        .url(url.clone())
        .status(status)
        .header(header::CONTENT_TYPE, "application/json");
    let retry = [&error(event)["headers"], &event["headers"]]
        .into_iter()
        .filter_map(Value::as_object)
        .flatten()
        .filter(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
        .find_map(|(_, value)| {
            let text = value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_u64().map(|n| n.to_string()))?;
            header::HeaderValue::from_str(&text).ok()
        });
    if let Some(retry) = retry {
        builder = builder.header(header::RETRY_AFTER, retry);
    }
    builder
        .body(json!({"error":error(event)}).to_string())
        .unwrap()
        .into()
}

enum Frame {
    Event(Value),
    Heartbeat,
    Closed,
}

async fn read(socket: &mut Socket) -> std::io::Result<Frame> {
    use std::io::Error;
    let Some(frame) = socket.next().await else {
        return Ok(Frame::Closed);
    };
    match frame.map_err(|error| match error {
        responses_codec::Error::Io(io) => io,
        responses_codec::Error::Protocol(
            responses_codec::error::ProtocolError::ResetWithoutClosingHandshake,
        ) => Error::new(std::io::ErrorKind::UnexpectedEof, error),
        _ => Error::other(error),
    })? {
        Message::Ping(_) => {
            // Tungstenite queued the matching Pong on read.
            socket.flush().await.map_err(Error::other)?;
            Ok(Frame::Heartbeat)
        }
        Message::Pong(_) => Ok(Frame::Heartbeat),
        Message::Close(_) => {
            let _ = socket.flush().await;
            Ok(Frame::Closed)
        }
        Message::Text(data) => serde_json::from_str(&data)
            .map(Frame::Event)
            .map_err(|err| Error::new(std::io::ErrorKind::InvalidData, err)),
        _ => Err(Error::new(
            std::io::ErrorKind::InvalidData,
            "Expected Responses text frame",
        )),
    }
}

fn framed(event: &Value) -> String {
    format!("data: {event}\n\n")
}

// Evidence of a turn, not a filter on forwarded events. In particular, an
// unfamiliar response.* telemetry event must not disable the probe deadline.
fn starts_turn(kind: &str) -> bool {
    let Some(event) = kind.strip_prefix("response.") else {
        return kind == "error";
    };
    match event.split_once('.') {
        None => matches!(
            event,
            "created"
                | "queued"
                | "in_progress"
                | "completed"
                | "incomplete"
                | "done"
                | "failed"
                | "cancelled"
        ),
        Some((family, phase)) => matches!(
            (family, phase),
            (
                "output_item" | "content_part" | "reasoning_summary_part",
                "added" | "done"
            ) | ("output_text", "annotation.added")
                | ("reasoning", "delta")
                | (
                    "output_text"
                        | "refusal"
                        | "reasoning_summary_text"
                        | "reasoning_text"
                        | "function_call_arguments"
                        | "custom_tool_call_input"
                        | "audio"
                        | "audio_transcript"
                        | "code_interpreter_call_code"
                        | "mcp_call_arguments",
                    "delta" | "done"
                )
                | (
                    "web_search_call" | "file_search_call",
                    "in_progress" | "searching" | "completed"
                )
                | (
                    "code_interpreter_call",
                    "in_progress" | "interpreting" | "completed"
                )
                | (
                    "image_generation_call",
                    "in_progress" | "generating" | "partial_image" | "completed"
                )
                | (
                    "mcp_call" | "mcp_list_tools",
                    "in_progress" | "completed" | "failed"
                )
        ),
    }
}

/// Wait through replay-safe metadata so a wrapped status can still become a
/// checked HTTP error. After the first content event the body exclusively owns
/// the connection; dropping that body cannot leave a reader consuming tokens.
pub(super) async fn open(
    request: &mut Request,
    body: Value,
    options: &RequestOptions,
    provider: &ResolvedProvider,
    mut recording: Option<&mut Attempt>,
) -> Result<Option<Response>> {
    let Some(id) = options.session_id.as_deref().filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    if body["stream"] != true
        || !body["input"].is_array()
        || body.get("previous_response_id").is_some()
        || options.compact
        || options.suggestion_guard.is_some()
        || !matches!(options.purpose.as_str(), "main" | "subagent")
        // It only has HTTP. A refused upgrade every 30 seconds delays the answer.
        || super::provider_manager::deepseek_platform(&provider.provider.base_url)
    {
        return Ok(None);
    }
    let pool = options.codex_pool.clone();
    let transport = crate::config::responses_transport::resolve(options.settings_root.as_deref());
    let key = Key::new(request, provider, transport.compression);
    let endpoint = capability::endpoint(&key.url, &key.model);
    let idle = super::model_http::configured_idle()?;
    let (parked, mut reason) = {
        let mut sessions = pool.sessions.lock().unwrap();
        let session = sessions.entry(id.into()).or_default();
        let parked = session.idle.take();
        if session.loss.is_some_and(|(previous, until, repeat)| {
            repeat && previous == endpoint && until > Instant::now()
        }) {
            if let Some(record) = recording {
                record.websocket_fallback("loss_cooldown");
            }
            return Ok(None);
        }
        (parked, session.reconnect.take().unwrap_or("new_connection"))
    };
    if transport.force_http {
        if let Some(record) = recording {
            record.websocket_fallback("force_http");
        }
        return Ok(None);
    }
    let deadline = Instant::now() + idle.min(FIRST_EVENT);
    let mut probe = match timeout_at(deadline, Probe::begin(endpoint)).await {
        Ok(Some(probe)) => probe,
        result => {
            if let Some(record) = recording {
                record.websocket_fallback(if result.is_err() {
                    "probe_timeout"
                } else {
                    "endpoint_cooldown"
                });
            }
            return Ok(None);
        }
    };
    let mut reused = None;
    let mut prior = Value::Null;
    if let Some(mut old) = parked {
        if old.key == key {
            let (tx, rx) = oneshot::channel();
            reason = "checkout_closed";
            if old.checkout.send(tx).is_ok() {
                match timeout_at(deadline, rx).await {
                    Ok(Ok(connection)) if connection.opened_at.elapsed() >= MAX_CONNECTION_AGE => {
                        reason = "connection_age"
                    }
                    Ok(Ok(connection)) => {
                        reused = Some(connection);
                        reason = "no_previous_response";
                    }
                    Err(_) => reason = "checkout_timeout",
                    Ok(Err(_)) => {}
                }
            }
        } else {
            reason = "connection_key_changed";
        }
        let (code, end) = match old.closed.try_recv() {
            Ok((why, code, end)) => {
                reason = why;
                (code, end)
            }
            Err(_) => (None, Instant::now()),
        };
        prior = json!({"id":old.id, "age_ms":end.duration_since(old.opened).as_millis(),
            "idle_ms":end.duration_since(old.parked).as_millis(), "close_code":code});
    }
    let mut fallback = "first_event_timeout";
    'send: for retry in 0..=1 {
        crate::foreground::check()?;
        let is_reused = reused.is_some();
        let mut connection = match reused.take() {
            Some(connection) => connection,
            None => match connect(request, deadline, key.compression).await {
                Open::Connected(connection) => *connection,
                Open::Rejected(response) => {
                    if let Some(record) = recording.as_deref_mut() {
                        record.transport("websocket", None, 0, Some("upgrade_rejected"));
                    }
                    return Ok(Some(response));
                }
                Open::Fallback => {
                    fallback = if Instant::now() >= deadline {
                        "upgrade_timeout"
                    } else {
                        "upgrade_failed"
                    };
                    break;
                }
            },
        };
        let previous = connection.previous.take();
        let (wire, full_reason) = Create::new(&body, previous.as_ref(), reason);
        let text = serde_json::to_string(&wire)?;
        let bytes = text.len();
        provider.ensure_current()?;
        crate::foreground::check()?;
        if let Some(record) = recording.as_deref_mut() {
            record.websocket_connection(json!({"id":connection.id, "reused":is_reused,
                "age_ms":connection.opened_at.elapsed().as_millis(), "previous":prior,
                "open_reason":(!is_reused).then_some(reason)}));
        }
        match timeout_at(deadline, connection.socket.send(Message::Text(text.into()))).await {
            Ok(Ok(())) => (),
            result => {
                fallback = if result.is_err() {
                    "send_timeout"
                } else {
                    "send_error"
                };
                break;
            }
        }
        if let Some(record) = recording.as_deref_mut() {
            record.transport("websocket", wire.previous_response_id, bytes, full_reason);
        }
        drop(wire);
        drop(previous);
        let mut prelude = Vec::new();
        let mut size = 0;
        let mut accepted = false;
        let first = loop {
            if !accepted && Instant::now() >= deadline {
                break 'send;
            }
            let until = if accepted {
                Instant::now() + idle
            } else {
                deadline
            };
            let mut event = match timeout_at(until, read(&mut connection.socket)).await {
                Ok(Ok(Frame::Heartbeat)) => continue,
                Ok(Ok(Frame::Event(event))) => event,
                result if !accepted => {
                    fallback = match result {
                        Ok(Ok(Frame::Closed)) => "first_event_closed",
                        Ok(Err(_)) => "first_event_error",
                        _ => "first_event_timeout",
                    };
                    break 'send;
                }
                Ok(Err(err)) if err.kind() == std::io::ErrorKind::InvalidData => {
                    return Err(err.into())
                }
                _ => {
                    pool.lost(id, &key, "prelude_lost");
                    break None; // Once an event arrived, normal stream retry rules apply.
                }
            };
            if event["type"].is_null() && !event["error"].is_null() {
                event["type"] = json!("error");
            }
            if !accepted {
                let kind = event["type"].as_str().unwrap_or_default();
                if kind == "error" && event["error"]["code"] == "websocket_not_supported" {
                    fallback = "websocket_not_supported";
                    if let Some(id) = event["error"]["fallback_id"]
                        .as_str()
                        .filter(|id| id.len() <= 256)
                        .and_then(|id| header::HeaderValue::from_str(id).ok())
                    {
                        request.headers_mut().insert("x-llm-proxy-fallback-id", id);
                    }
                    break 'send;
                }
                // A 101, pings, Codex rate limits, metadata and timing do not
                // establish support or extend the absolute first-event timer.
                if starts_turn(kind) || !event["error"].is_null() {
                    accepted = true;
                    probe.finish(true);
                }
            }
            if matches!(event["type"].as_str(), Some("error" | "response.failed")) {
                let code = error(&event)["code"].as_str();
                if crate::performance::continuation_reset(code) {
                    if retry == 0 {
                        prior = json!({"id":connection.id, "age_ms":connection.opened_at.elapsed().as_millis()});
                        reason = "continuation_reset";
                        continue 'send;
                    }
                    // One free reset per attempt. Repeated expiry uses the
                    // ordinary bounded retry policy, not the proxy-loss tally.
                    return Err(crate::performance::RequestFailure::remote_event(
                        &event, None, None, false,
                    )
                    .into());
                }
                // Socket losses belong to the stream budget, even when the
                // proxy attached an HTTP status to its error frame.
                if code != Some("websocket_error") {
                    if let Some(status) =
                        crate::performance::RequestFailure::remote_event(&event, None, None, false)
                            .status()
                    {
                        return Ok(Some(rejected(&key.url, &event, status)));
                    }
                }
            }
            if accepted
                && !super::stream_retry::empty_prelude_value(&event)
                && !super::provider_runtime::responses_metadata(&event)
            {
                break Some(event);
            }
            let frame = framed(&event);
            size += frame.len();
            if !accepted && size > MAX_MESSAGE {
                fallback = "prelude_too_large";
                break 'send;
            }
            anyhow::ensure!(
                size <= MAX_MESSAGE,
                "Provider WebSocket prelude exceeds 64 MiB"
            );
            // Keep private reasoning for successful item-only completions,
            // but discard it with this prelude on a connection reset.
            let item = (event["type"] == "response.output_item.done").then(|| event["item"].take());
            prelude.push((frame, item));
        };
        return Ok(Some(into_response(
            connection,
            pool,
            id.to_owned(),
            key,
            body,
            prelude,
            first,
            idle,
        )?));
    }
    probe.finish(false);
    if let Some(record) = recording {
        record.websocket_fallback(fallback);
    }
    Ok(None)
}

fn into_response(
    mut connection: Connection,
    pool: Arc<Pool>,
    id: String,
    key: Key,
    body: Value,
    prelude: Vec<(String, Option<Value>)>,
    first: Option<Value>,
    idle: Duration,
) -> Result<Response> {
    let url = key.url.clone();
    let stream = async_stream::try_stream! {
        let mut items = Vec::new();
        for (frame, item) in prelude {
            items.extend(item);
            yield frame;
        }
        let mut next = first;
        while let Some(mut event) = next.take() {
            // BodyIdle owns the 90s content deadline on both transports. A
            // competing socket timer would mask its typed stall diagnostic.
            // Also bound private reasoning that hasn't armed BodyIdle yet.
            let read_idle = if super::stream_retry::after_reasoning(&event) {
                idle.min(super::stream_retry::REASONING_GAP_TIMEOUT)
            } else {
                idle
            };
            let frame = framed(&event);
            match event["type"].as_str() {
                Some("response.completed") => {
                    let response = &mut event["response"];
                    if let Some(response_id) = response["id"].as_str().filter(|id| !id.is_empty()).map(str::to_owned) {
                        let output = response["output"].take();
                        // A server may provide only output_item.done events.
                        // Never infer an empty prefix from a missing output.
                        if output.is_array() || !items.is_empty() {
                            if let Value::Array(output) = output {
                                if !output.is_empty() { items = output; }
                            }
                            connection.previous = Some(Previous { body, id: response_id, output: items });
                        }
                    }
                    yield frame;
                    pool.park(id, key, connection);
                    break;
                }
                Some("error" | "response.failed" | "response.incomplete") => {
                    if error(&event)["code"] == "websocket_error" {
                        pool.lost(&id, &key, "websocket_error");
                    }
                    yield frame;
                    break;
                }
                Some("response.output_item.done") => items.push(event["item"].take()),
                _ => (),
            }
            yield frame;
            loop {
                let frame = timeout(read_idle, read(&mut connection.socket)).await
                    .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()));
                match &frame {
                    Ok(Frame::Closed) => pool.lost(&id, &key, "stream_closed"),
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => pool.lost(&id, &key, "stream_timeout"),
                    Err(_) => pool.lost(&id, &key, "stream_error"),
                    _ => (),
                }
                match frame? {
                    Frame::Heartbeat => yield ": ping\n\n".to_owned(),
                    Frame::Event(event) => { next = Some(event); break; }
                    Frame::Closed => break,
                }
            }
        }
    };
    let stream = stream.map(|item: std::io::Result<String>| item);
    let response = axum::http::Response::builder()
        .url(url)
        .extension(Framed)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(reqwest::Body::wrap_stream(stream))?;
    Ok(response.into())
}

#[cfg(test)]
mod tests;
