use super::*;
use crate::terminal::input::TerminalInput;
use deepseek_code_core::services::compaction;
use serde_json::{json, Value};

#[tokio::test]
async fn manual_compact_requires_a_fresh_answer_even_in_yolo() -> Result<()> {
    let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| async move {
            sent.send(body).unwrap();
            (
                [("content-type", "text/event-stream")],
                "data: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Portable summary of earlier work.\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            )
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let root = tempfile::tempdir()?;
    let paths = RuntimePaths::new(root.path().join("data"))?;
    let store = SessionStore::new(paths.open_database()?);
    let id = store.create(root.path(), "target-model", "target")?;
    let mut cli = crate::args::Cli::try_parse_with_mode_source(["dcl", "--print", "--yolo"])?;
    cli.normalize();
    let selection = crate::config::Selection {
        providers: vec![serde_json::from_value(json!({
            "id":"target", "name":"Target", "base_url":format!("http://{address}/v1"),
            "api_key":"fixture-only", "api_format":"openai", "enabled":true,
            "models":[{"id":"target-model", "name":"Target", "enabled":true,
                "max_tokens":8192, "context_window":128000, "supports_vision":false, "supports_web_search":false}]
        }))?],
        provider_id: "target".into(),
        model: "target-model".into(),
    };
    let mut session = Session::open(&cli, &paths, selection, Some(&id)).await?;
    store.append(&id, "user", "private readable history")?;
    store.append(&id, "assistant", "earlier work")?;
    let boundary = compaction::commit(
        &store.db,
        compaction::prepare(&store.db, &id)?,
        "native summary",
    )?;
    let native = json!({"provider":"gone", "model":"gpt-6-astra", "api":"openai-responses",
        "base_url":"https://example.invalid", "compaction":true,
        "items":[{"type":"compaction", "encrypted_content":"opaque-sentinel"}]
    });
    store.db.shard_sql(&id, |conn| {
        conn.execute(
            "INSERT INTO deepseek_code_native_boundaries(message_id,value) VALUES(?1,?2)",
            [boundary.message_id, native.to_string()],
        )
    })??;
    store.append(&id, "user", "what next?")?;
    store.append(&id, "assistant", "follow up")?;

    let command = "/compact keep this focus";
    let err = handle(command, &paths, &mut session, None)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("requires confirmation"),
        "{err:#}"
    );
    for answer in [None, Some(""), Some("no"), Some("yes")] {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let mut reader = TerminalInput::from(rx);
        reader.queue_prompt("yes".into());
        if let Some(answer) = answer {
            tx.send(answer.into()).unwrap();
        }
        drop(tx);
        assert!(requests.try_recv().is_err());
        let result = handle(command, &paths, &mut session, Some(&mut reader)).await;
        if answer == Some("yes") {
            assert!(result?);
        } else {
            let err = result.unwrap_err();
            assert!(format!("{err:#}").contains("not approved"), "{err:#}");
        }
    }
    let body = requests.try_recv()?.to_string();
    assert!(body.contains("keep this focus"), "{body}");
    assert!(body.contains("private readable history"), "{body}");
    assert!(!body.contains("opaque-sentinel"));
    assert!(requests.try_recv().is_err());
    server.abort();
    Ok(())
}
