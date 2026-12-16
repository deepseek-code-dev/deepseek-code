use super::{AppState, Path, State, StatusCode};
use axum::{http::header, response::IntoResponse};
use serde_json::Value;
use std::fmt::Write;

pub(super) async fn download(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, StatusCode> {
    let db = state.db_manager.clone();
    let (name, body) = tokio::task::spawn_blocking(move || {
        let (conversation, messages) = db
            .conversation_detail(&id)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let conversation = conversation.ok_or(StatusCode::NOT_FOUND)?;
        let suffix: String = id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect();
        Ok::<_, StatusCode>((
            format!("attachment; filename=\"conversation-{suffix}.md\""),
            markdown(
                conversation.title.as_deref().unwrap_or("Conversation"),
                &messages,
            ),
        ))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "text/markdown; charset=utf-8".to_owned(),
            ),
            (header::CONTENT_DISPOSITION, name),
        ],
        body,
    ))
}

fn markdown(title: &str, messages: &[Value]) -> String {
    let mut result = format!("# {title}\n");
    for message in messages {
        let Some(role @ ("assistant" | "user")) = message["role"].as_str() else {
            continue;
        };
        let text = match &message["content"] {
            Value::String(text) => text.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => continue,
        };
        if !text.is_empty() {
            let _ = writeln!(result, "\n## {role}\n\n{text}");
        }
    }
    result
}

#[test]
fn conversation_export_renders_message_text_not_private_blocks() {
    use serde_json::json;
    let messages = [
        json!({"role":"user","content":"问题"}),
        json!({"role":"system","content":"private"}),
        json!({"role":"assistant","content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"An answer"}]}),
    ];
    assert_eq!(
        markdown("A test", &messages),
        "# A test\n\n## user\n\n问题\n\n## assistant\n\nAn answer\n"
    );
}
