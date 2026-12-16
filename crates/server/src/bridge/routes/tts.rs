use super::AppState;
use crate::{api::error::ApiError, data_layout::DataLayout};
use axum::{
    extract::{Query, State},
    http::header,
    response::IntoResponse,
    routing::get,
    Router,
};
use deepseek_code_tts::Tts;
use serde::Deserialize;
use std::path::Path;

pub(in crate::bridge) fn routes(data_dir: &Path) -> Router<AppState> {
    let cache = DataLayout::from_root(data_dir).cache_dir("tts");
    Router::new()
        .route("/api/tts", get(speak))
        .with_state(Tts::new(cache))
}

#[derive(Deserialize)]
struct SpeechQuery {
    #[serde(default)]
    input: String,
}

async fn speak(
    State(tts): State<Tts>,
    Query(query): Query<SpeechQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let input = query.input.trim();
    if input.is_empty() || input.chars().count() > 500 {
        return Err(ApiError::bad_request(
            "input must contain 1 to 500 characters",
        ));
    }
    let audio = tts.synthesize(input).await.map_err(|error| {
        tracing::warn!(module = "TTS", "Local speech synthesis failed: {error:#}");
        ApiError::unavailable("Local speech synthesis failed; check the server log and retry")
    })?;
    Ok((
        [
            (header::CONTENT_TYPE, "audio/wav"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        audio,
    ))
}
