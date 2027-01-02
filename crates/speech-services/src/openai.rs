//! OpenAI's speech services. Audio of the call leaves the computer here.
use super::{wav, Hints, Key, Samples, SpeechService, SpeechStream, MAX_TURN, VOICE_HZ, WAIT};
use anyhow::{bail, ensure, Context};
use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures::{SinkExt, StreamExt};
use reqwest::multipart;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::net::TcpStream;
use tokio::time::{timeout, Duration, Instant};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

const BASE: &str = "https://api.openai.com/v1";
const RECOGNIZER: &str = "gpt-transcribe";
/// The models of `/audio/speech` are shut down on 2027-01-06. This one takes
/// their place, and is only offered over a socket.
const SPEAKER: &str = "gpt-realtime-2.1-mini";
pub const OPENAI_VOICES: [&str; 10] = [
    "marin", "cedar", "alloy", "ash", "ballad", "coral", "echo", "sage", "shimmer", "verse",
];
/// This is a conversation model: left alone, it would answer the text.
const READ: &str = "You are the voice of an assistant on a call. Read the user's message aloud exactly as written, in the language it is written in. \
    Never answer it, comment on it, translate it, or add, leave out or change a word. Sound warm and natural, like a person talking to a friend, at an easy but lively pace.";

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
/// A socket that nobody reads does not notice that it was closed.
const FRESH: Duration = Duration::from_secs(50);
const IDLE: usize = 2;

/// Open sockets, and when each was last used.
#[derive(Clone, Default)]
struct Idle(Arc<Mutex<Vec<(Socket, Instant)>>>);

impl Idle {
    fn take(&self) -> Option<Socket> {
        let mut idle = self.0.lock().unwrap_or_else(|e| e.into_inner());
        idle.retain(|(_, used)| used.elapsed() < FRESH);
        idle.pop().map(|(socket, _)| socket)
    }

    fn put(&self, socket: Socket) {
        let mut idle = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if idle.len() < IDLE {
            idle.push((socket, Instant::now()));
        }
    }

    fn any(&self) -> bool {
        let idle = self.0.lock().unwrap_or_else(|e| e.into_inner());
        idle.iter().any(|(_, used)| used.elapsed() < FRESH / 2)
    }
}

pub struct OpenAi {
    http: reqwest::Client,
    base: String,
    key: Key,
    idle: Idle,
}

impl OpenAi {
    pub fn new(key: impl Fn() -> Option<String> + Send + Sync + 'static) -> Self {
        Self::at(BASE, key)
    }

    pub fn at(base: &str, key: impl Fn() -> Option<String> + Send + Sync + 'static) -> Self {
        Self {
            http: reqwest::Client::new(),
            base: base.to_owned(),
            key: Box::new(key),
            idle: Idle::default(),
        }
    }

    fn key(&self) -> anyhow::Result<String> {
        (self.key)().context("no OpenAI API key")
    }

    async fn open(&self) -> anyhow::Result<Socket> {
        let base = self.base.replacen("http", "ws", 1);
        let mut request = format!("{base}/realtime?model={SPEAKER}").into_client_request()?;
        let key = format!("Bearer {}", self.key()?);
        request.headers_mut().insert("authorization", key.parse()?);
        let (socket, _) = timeout(WAIT, connect_async(request)).await??;
        Ok(socket)
    }
}

/// The next speech of a response, or None at its end.
async fn next(socket: &mut Socket, samples: &mut Samples) -> anyhow::Result<Option<Vec<i16>>> {
    loop {
        let message = timeout(WAIT, socket.next()).await?;
        let text = match message.context("OpenAI closed the connection")?? {
            Message::Text(text) => text,
            Message::Close(_) => bail!("OpenAI closed the connection"),
            _ => continue,
        };
        let event: Value = serde_json::from_str(&text)?;
        match event["type"].as_str() {
            Some("response.output_audio.delta") => {
                let part = event["delta"].as_str().context("missing audio")?;
                return Ok(Some(samples.push(&STANDARD.decode(part)?)));
            }
            Some("response.done") => {
                let status = event["response"]["status"].as_str().unwrap_or("unknown");
                let error = &event["response"]["status_details"]["error"]["code"];
                ensure!(
                    status == "completed" && samples.whole(),
                    "OpenAI speech: {status} {}",
                    error.as_str().unwrap_or_default()
                );
                return Ok(None);
            }
            Some("error") => {
                let code = event["error"]["code"].as_str();
                bail!("OpenAI speech: {}", code.unwrap_or("error"));
            }
            _ => (),
        }
    }
}

#[async_trait]
impl SpeechService for OpenAi {
    fn name(&self) -> &'static str {
        "OpenAI"
    }

    fn voices(&self) -> &'static [&'static str] {
        &OPENAI_VOICES
    }

    fn ready(&self) -> bool {
        (self.key)().is_some()
    }

    fn reads_context(&self) -> bool {
        true
    }

    async fn connect(&self) {
        let http = timeout(WAIT, self.http.head(&self.base).send());
        let socket = async {
            if !self.idle.any() {
                if let Ok(socket) = self.open().await {
                    self.idle.put(socket);
                }
            }
        };
        let _ = tokio::join!(http, socket);
    }

    async fn recognize(&self, pcm: &[i16], hints: &Hints) -> anyhow::Result<String> {
        ensure!(pcm.len() <= MAX_TURN, "turn too long");
        #[derive(Deserialize)]
        struct Reply {
            text: String,
        }
        let file = multipart::Part::bytes(wav(pcm))
            .file_name("turn.wav")
            .mime_str("audio/wav")?;
        let mut form = multipart::Form::new()
            .part("file", file)
            .text("model", RECOGNIZER);
        // Calls are in English or Chinese.
        for language in hints.language.map_or(vec!["en", "zh"], |l| vec![l]) {
            form = form.text("languages[]", language);
        }
        if !hints.context.is_empty() {
            form = form.text("prompt", hints.context.clone());
        }
        let request = self
            .http
            .post(format!("{}/audio/transcriptions", self.base));
        let request = request.bearer_auth(self.key()?).multipart(form);
        let response = timeout(WAIT, request.send()).await?;
        let response = response.map_err(reqwest::Error::without_url)?;
        let status = response.status();
        ensure!(status.is_success(), "OpenAI recognition: HTTP {status}");
        let reply: Reply = timeout(WAIT, response.json()).await??;
        Ok(reply.text.trim().to_owned())
    }

    async fn speak(&self, text: &str, voice: &str) -> anyhow::Result<SpeechStream> {
        let request = json!({"type": "response.create", "response": {
            // Every sentence stands alone.
            "conversation": "none",
            "output_modalities": ["audio"],
            "audio": {"output": {"voice": voice, "format": {"type": "audio/pcm", "rate": VOICE_HZ}}},
            "instructions": READ,
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}],
        }})
        .to_string();
        let mut socket = match self.idle.take() {
            Some(socket) => socket,
            None => self.open().await?,
        };
        socket.send(Message::Text(request)).await?;
        // Dropping the stream closes the socket, which ends the response.
        let start = Some((socket, Samples::default(), self.idle.clone()));
        let parts = futures::stream::try_unfold(start, |state| async move {
            let Some((mut socket, mut samples, idle)) = state else {
                return Ok(None);
            };
            match next(&mut socket, &mut samples).await? {
                Some(pcm) => Ok(Some((pcm, Some((socket, samples, idle))))),
                None => {
                    idle.put(socket);
                    Ok(None)
                }
            }
        });
        Ok(Box::pin(parts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Bytes, http::HeaderMap, routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    /// Counts its sockets.
    async fn speaker(listener: TcpListener, sockets: Arc<AtomicUsize>) {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let check = |request: &Request, response: Response| {
                assert_eq!(request.headers()["authorization"], "Bearer key");
                assert_eq!(request.uri().path(), "/realtime");
                Ok(response)
            };
            // The other connection is for recognition.
            if let Ok(socket) = accept_hdr_async(stream, check).await {
                sockets.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(read_aloud(socket));
            }
        }
    }

    async fn read_aloud(mut socket: WebSocketStream<TcpStream>) {
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            let event: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(event["type"], "response.create");
            let response = &event["response"];
            assert_eq!(response["audio"]["output"]["format"]["rate"], 24_000);
            assert_eq!(response["audio"]["output"]["voice"], "marin");
            let text = &response["input"][0]["content"][0]["text"];
            let mut events = vec![json!({"type": "session.created"})];
            // Samples are split between parts.
            for part in [&[1u8, 0, 2][..], &[0, 3], &[1]] {
                events.push(
                    json!({"type": "response.output_audio.delta", "delta": STANDARD.encode(part)}),
                );
            }
            let status = if text == "Fail." {
                "failed"
            } else {
                "completed"
            };
            events.push(json!({"type": "response.done", "response": {"status": status}}));
            for event in events {
                socket.send(Message::Text(event.to_string())).await.unwrap();
            }
        }
    }

    async fn recognizer(listener: TcpListener) {
        let app = Router::new().route(
            "/audio/transcriptions",
            post(|headers: HeaderMap, body: Bytes| async move {
                assert_eq!(headers["authorization"], "Bearer key");
                let body = String::from_utf8_lossy(&body);
                let has = |name: &str, value: &str| {
                    let field = format!("name=\"{name}\"\r\n\r\n{value}\r\n");
                    body.contains(&field)
                };
                assert!(has("model", "gpt-transcribe") && body.contains("RIFF"));
                let hinted = has("prompt", "Which city? Honolulu");
                // Without a hint it may be either language.
                assert!(has("languages[]", "en") && has("languages[]", "zh") != hinted);
                let text = if hinted { "Honolulu." } else { " Hello. " };
                Json(json!({"text": text, "languages": []}))
            }),
        );
        axum::serve(listener, app).await.unwrap();
    }

    async fn service() -> (OpenAi, TcpListener) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        (OpenAi::at(&base, || Some("key".into())), listener)
    }

    #[tokio::test]
    async fn recognizes_a_turn_with_hints() {
        let (service, listener) = service().await;
        tokio::spawn(recognizer(listener));
        let none = Hints::default();
        assert_eq!(service.recognize(&[7; 320], &none).await.unwrap(), "Hello.");
        let hints = Hints {
            language: Some("en"),
            context: "Which city? Honolulu".into(),
        };
        assert_eq!(
            service.recognize(&[7; 320], &hints).await.unwrap(),
            "Honolulu."
        );
        let signed_out = OpenAi::at("http://127.0.0.1:1", || None);
        assert!(!signed_out.ready());
        assert!(signed_out.recognize(&[0], &none).await.is_err());
        assert!(signed_out.speak("Hi.", "marin").await.is_err());
    }

    #[tokio::test]
    async fn reads_sentences_over_one_socket() {
        let sockets = Arc::new(AtomicUsize::new(0));
        let (service, listener) = service().await;
        tokio::spawn(speaker(listener, sockets.clone()));
        service.connect().await;
        for _ in 0..3 {
            let parts: Vec<_> = service.speak("Hi.", "marin").await.unwrap().collect().await;
            let pcm: Vec<i16> = parts.into_iter().flat_map(Result::unwrap).collect();
            assert_eq!(pcm, [1, 2, 259]);
        }
        assert_eq!(sockets.load(Ordering::SeqCst), 1);
        let parts: Vec<_> = service
            .speak("Fail.", "marin")
            .await
            .unwrap()
            .collect()
            .await;
        assert!(parts.last().unwrap().is_err());
        // A socket that failed is not used again.
        assert!(!service.idle.any());
    }
}
