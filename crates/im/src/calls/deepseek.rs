//! DeepSeek's speech services. Audio of the call leaves the computer here.
use super::VOICE_HZ;
use anyhow::{bail, ensure, Context};
use futures::{Stream, StreamExt};
use reqwest::{multipart, RequestBuilder, Response};
use serde::Deserialize;
use serde_json::json;
use tokio::time::{timeout, Duration};

const BASE: &str = "https://api.deepseek.com/v1/tools";
const ASR_HZ: usize = 16_000;
/// The service takes two minutes.
const MAX_TURN: usize = 110 * ASR_HZ;
/// Someone is waiting, and the local models can take over.
const WAIT: Duration = Duration::from_secs(5);

type Key = Box<dyn Fn() -> Option<String> + Send + Sync>;

pub struct DeepSeek {
    http: reqwest::Client,
    base: String,
    key: Key,
}

fn wav(pcm: &[i16]) -> Vec<u8> {
    let bytes = pcm.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend((36 + bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1u16, 1].into_iter().flat_map(u16::to_le_bytes));
    out.extend(
        [ASR_HZ as u32, 2 * ASR_HZ as u32]
            .into_iter()
            .flat_map(u32::to_le_bytes),
    );
    out.extend([2u16, 16].into_iter().flat_map(u16::to_le_bytes));
    out.extend_from_slice(b"data");
    out.extend(bytes.to_le_bytes());
    out.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    out
}

impl DeepSeek {
    /// `key` is asked for every request, so a new key needs no restart.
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

    pub fn ready(&self) -> bool {
        (self.key)().is_some()
    }

    /// Connects ahead of the next request, which otherwise waits for that.
    pub async fn connect(&self) {
        let _ = timeout(WAIT, self.http.head(&self.base).send()).await;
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

    /// The words of one turn of mono 16 kHz speech.
    pub async fn recognize(&self, pcm: &[i16]) -> anyhow::Result<String> {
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

    /// Mono speech at [`VOICE_HZ`], as it is made. An error means that the
    /// rest is missing.
    pub async fn speak(
        &self,
        text: &str,
        voice: &str,
    ) -> anyhow::Result<impl Stream<Item = anyhow::Result<Vec<i16>>> + Send + Unpin> {
        const { assert!(VOICE_HZ == 24_000) };
        let request = self.http.post(format!("{}/tts", self.base));
        let body = json!({"text": text, "voice_id": voice, "format": "pcm"});
        let body = self.send(request.json(&body)).await?.bytes_stream();
        let parts = futures::stream::try_unfold((body, None), |(mut body, mut odd)| async move {
            let Some(part) = timeout(WAIT, body.next()).await? else {
                if odd.is_some() {
                    bail!("incomplete speech");
                }
                return Ok(None);
            };
            let part = part.map_err(reqwest::Error::without_url)?;
            let mut pcm = Vec::with_capacity(part.len() / 2 + 1);
            for byte in part {
                match odd.take() {
                    Some(low) => pcm.push(i16::from_le_bytes([low, byte])),
                    None => odd = Some(byte),
                }
            }
            Ok(Some((pcm, (body, odd))))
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
        assert_eq!(service.recognize(&[7; 320]).await.unwrap(), "Hello.");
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
        assert!(signed_out.recognize(&[0]).await.is_err());
    }
}
