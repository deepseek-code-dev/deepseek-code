//! DeepSeek's speech services. Audio of the call leaves the computer here.
use super::service::{wav, Hints, Key, Samples, SpeechService, SpeechStream, MAX_TURN, WAIT};
use super::VOICE_HZ;
use anyhow::{bail, ensure, Context};
use async_trait::async_trait;
use futures::StreamExt;
use reqwest::{multipart, RequestBuilder, Response};
use serde::Deserialize;
use serde_json::json;
use tokio::time::timeout;

const BASE: &str = "https://api.deepseek.com/v1/tools";

pub const DEEPSEEK_VOICES: [&str; 2] = ["stella", "tide"];

pub struct DeepSeek {
    http: reqwest::Client,
    base: String,
    key: Key,
}

impl DeepSeek {
    pub fn new(key: impl Fn() -> Option<String> + Send + Sync + 'static) -> Self {
        Self::at(BASE, key)
    }

    pub fn at(base: &str, key: impl Fn() -> Option<String> + Send + Sync + 'static) -> Self {
        Self {
            http: reqwest::Client::new(),
            base: base.to_owned(),
            key: Box::new(key),
        }
    }

    async fn send(&self, request: RequestBuilder) -> anyhow::Result<Response> {
        let key = (self.key)().context("no DeepSeek API key")?;
        let response = timeout(WAIT, request.bearer_auth(key).send())
            .await?
            .map_err(reqwest::Error::without_url)?;
        let status = response.status();
        ensure!(status.is_success(), "DeepSeek speech: HTTP {status}");
        Ok(response)
    }
}

#[async_trait]
impl SpeechService for DeepSeek {
    fn name(&self) -> &'static str {
        "DeepSeek"
    }

    fn voices(&self) -> &'static [&'static str] {
        &DEEPSEEK_VOICES
    }

    fn ready(&self) -> bool {
        (self.key)().is_some()
    }

    async fn connect(&self) {
        let _ = timeout(WAIT, self.http.head(&self.base).send()).await;
    }

    /// This service takes no hints.
    async fn recognize(&self, pcm: &[i16], _: &Hints) -> anyhow::Result<String> {
        #[derive(Deserialize)]
        struct Reply {
            text: String,
        }
        ensure!(pcm.len() <= MAX_TURN, "turn too long");
        let file = multipart::Part::bytes(wav(pcm))
            .file_name("turn.wav")
            .mime_str("audio/wav")?;
        let form = multipart::Form::new().part("file", file);
        let request = self.http.post(format!("{}/asr", self.base));
        let response = self.send(request.multipart(form)).await?;
        let reply: Reply = timeout(WAIT, response.json()).await??;
        Ok(reply.text.trim().to_owned())
    }

    async fn speak(&self, text: &str, voice: &str) -> anyhow::Result<SpeechStream> {
        const { assert!(VOICE_HZ == 24_000) };
        let request = self.http.post(format!("{}/tts", self.base));
        let body = json!({"text": text, "voice_id": voice, "format": "pcm"});
        let body = self.send(request.json(&body)).await?.bytes_stream();
        let start = (body, Samples::default());
        let parts = futures::stream::try_unfold(start, |(mut body, mut samples)| async move {
            let Some(part) = timeout(WAIT, body.next()).await? else {
                if !samples.whole() {
                    bail!("incomplete speech");
                }
                return Ok(None);
            };
            let pcm = samples.push(&part.map_err(reqwest::Error::without_url)?);
            Ok(Some((pcm, (body, samples))))
        });
        Ok(Box::pin(parts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, Bytes},
        http::{HeaderMap, StatusCode},
        routing::post,
        Json, Router,
    };
    use serde_json::Value;

    async fn service() -> DeepSeek {
        let app = Router::new()
            .route(
                "/asr",
                post(|headers: HeaderMap, body: Bytes| async move {
                    assert_eq!(headers["authorization"], "Bearer key");
                    let at = body.windows(4).position(|w| w == b"RIFF").unwrap();
                    let wav = hound::WavReader::new(&body[at..]).unwrap();
                    assert_eq!((wav.spec().sample_rate, wav.duration()), (16_000, 320));
                    Json(json!({"request_id": "1", "text": " Hello. ", "duration_ms": 20}))
                }),
            )
            .route(
                "/tts",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["format"], "pcm");
                    if body["voice_id"] != "stella" {
                        return (StatusCode::BAD_REQUEST, Body::empty());
                    }
                    // Samples are split between parts.
                    let parts = [vec![1u8, 0, 2], vec![0, 3], vec![1]];
                    let parts = parts.map(Ok::<_, std::io::Error>);
                    (
                        StatusCode::OK,
                        Body::from_stream(futures::stream::iter(parts)),
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        DeepSeek::at(&base, || Some("key".into()))
    }

    #[tokio::test]
    async fn sends_a_wav_and_joins_split_samples() {
        let service = service().await;
        assert_eq!(
            service
                .recognize(&[7; 320], &Hints::default())
                .await
                .unwrap(),
            "Hello."
        );
        let parts: Vec<_> = service
            .speak("Hi.", "stella")
            .await
            .unwrap()
            .collect()
            .await;
        let pcm: Vec<i16> = parts.into_iter().flat_map(Result::unwrap).collect();
        assert_eq!(pcm, [1, 2, 259]);
        assert!(service.speak("Hi.", "nobody").await.is_err());
        let signed_out = DeepSeek::at("http://127.0.0.1:1", || None);
        assert!(!signed_out.ready());
        assert!(signed_out.recognize(&[0], &Hints::default()).await.is_err());
    }
}
