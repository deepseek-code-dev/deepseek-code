use super::*;
use crate::channel::{Attachment, AttachmentKind};
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Redirect};
use axum::{routing::post, Json, Router};
use tokio::net::TcpListener;

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Ok,
    NoScope,
    WrongHost,
    Redirect,
    Broken,
    Mismatch,
    Refused,
}

async fn setup(
    dir: &tempfile::TempDir,
    scenario: Scenario,
) -> (
    SlackChannel,
    mpsc::UnboundedReceiver<(String, HeaderMap, Bytes)>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upload = match scenario {
        Scenario::WrongHost => "https://files.slack.com.invalid/private".to_string(),
        Scenario::Broken => {
            let broken = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/private", broken.local_addr().unwrap());
            tokio::spawn(async move { drop(broken.accept().await.unwrap()) });
            url
        }
        _ => format!("{base}/upload?signature=private"),
    };
    let (tx, rx) = mpsc::unbounded_channel();
    let router = Router::new().fallback(post(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        let upload = upload.clone();
        let tx = tx.clone();
        async move {
            tx.send((uri.path().to_string(), headers, body)).unwrap();
            match uri.path() {
                "/files.getUploadURLExternal" if scenario == Scenario::NoScope => {
                    Json(json!({"ok":false,"error":"missing_scope"})).into_response()
                }
                "/files.getUploadURLExternal" => {
                    Json(json!({"ok":true,"file_id":"F1","upload_url":upload})).into_response()
                }
                "/upload" if scenario == Scenario::Redirect => {
                    Redirect::temporary("/unexpected").into_response()
                }
                "/upload" => "OK - 4".into_response(),
                "/files.completeUploadExternal" if scenario == Scenario::Refused => (
                    StatusCode::FORBIDDEN,
                    Json(json!({"ok":true,"files":[{"id":"F1"}]})),
                )
                    .into_response(),
                "/files.completeUploadExternal" => {
                    let id = if scenario == Scenario::Mismatch {
                        "F2"
                    } else {
                        "F1"
                    };
                    Json(json!({"ok":true,"files":[{"id":id}]})).into_response()
                }
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
    }));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
    state
        .save_account(AccountRecord {
            channel_id: "slack".into(),
            account_id: "UBOT".into(),
            display_name: None,
            data: json!({"account_id":"UBOT","bot_token":"fixture","app_token":"unused"}),
            updated_at: Utc::now(),
        })
        .await
        .unwrap();
    (SlackChannel::with_api_base(state, base).unwrap(), rx)
}

fn fixture(dir: &tempfile::TempDir) -> (ChatTarget, OutboundMessage) {
    let file = Attachment {
        kind: AttachmentKind::File,
        filename: "a +.zip".into(),
        path: dir.path().join("a +.zip"),
        mime_type: None,
        transcript: None,
    };
    std::fs::write(&file.path, b"a\x00\xffz").unwrap();
    let target = ChatTarget {
        channel_id: "slack".into(),
        account_id: "UBOT".into(),
        chat_id: "D1".into(),
        thread_id: None,
    };
    (target, OutboundMessage::attachment(file, None))
}

#[tokio::test]
async fn share_once_in_dm_or_thread_without_forwarding_auth() {
    let dir = tempfile::tempdir().unwrap();
    let (ch, mut requests) = setup(&dir, Scenario::Ok).await;
    assert!(ch.capabilities().supports_media_send);
    let (mut target, mut message) = fixture(&dir);
    for threaded in [false, true] {
        if threaded {
            target.chat_id = "C2".into();
            target.thread_id = Some("123.000001".into());
            message.text = "报告".into();
        }
        let receipt = ch.send(&target, message.clone()).await.unwrap();
        assert_eq!(receipt.message_id, "F1");
        let (path, headers, body) = requests.try_recv().unwrap();
        assert_eq!(path, "/files.getUploadURLExternal");
        assert_eq!(headers["authorization"], "Bearer fixture");
        assert_eq!(headers["content-type"], "application/x-www-form-urlencoded");
        assert_eq!(body.as_ref(), b"filename=a+%2B.zip&length=4");
        let (path, headers, body) = requests.try_recv().unwrap();
        assert_eq!(path, "/upload");
        assert!(!headers.contains_key("authorization"));
        assert_eq!(headers["content-length"], "4");
        assert_eq!(body.as_ref(), b"a\x00\xffz");
        let (path, headers, body) = requests.try_recv().unwrap();
        assert_eq!(path, "/files.completeUploadExternal");
        assert_eq!(headers["authorization"], "Bearer fixture");
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["files"], json!([{"id":"F1","title":"a +.zip"}]));
        assert_eq!(body["channel_id"], target.chat_id);
        if threaded {
            assert_eq!(body["thread_ts"], "123.000001");
            assert_eq!(body["initial_comment"], "报告");
        } else {
            assert!(body.get("thread_ts").is_none() && body.get("initial_comment").is_none());
        }
        assert!(ch
            .edit(&target, &receipt, OutboundMessage::text("x"))
            .await
            .is_err());
        assert!(requests.try_recv().is_err());
    }
}

#[tokio::test]
async fn upload_errors_stop_before_the_next_step_without_leaking_signed_urls() {
    for (scenario, expected, calls) in [
        (Scenario::NoScope, "missing_scope", 1),
        (Scenario::WrongHost, "untrusted", 1),
        (Scenario::Redirect, "307", 2),
        (Scenario::Broken, "upload failed", 1),
        (Scenario::Mismatch, "unconfirmed", 3),
        (Scenario::Refused, "403", 3),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (ch, requests) = setup(&dir, scenario).await;
        let (target, mut message) = fixture(&dir);
        message.text = "do not post separately".into();
        let err = ch.send(&target, message).await.unwrap_err().to_string();
        assert!(err.contains(expected), "{err}");
        assert!(!err.contains("private") && !err.contains("fixture"));
        assert_eq!(requests.len(), calls);
    }
}

#[tokio::test]
async fn invalid_files_and_ambiguous_destinations_never_request_a_slot() {
    let dir = tempfile::tempdir().unwrap();
    let (ch, requests) = setup(&dir, Scenario::Ok).await;
    let (mut target, mut message) = fixture(&dir);
    for chat in ["", "D1,C2", "U1", "#general"] {
        target.chat_id = chat.into();
        assert!(ch.send(&target, message.clone()).await.is_err());
    }
    target.chat_id = "D1".into();
    let file = &message.attachments[0];
    let handle = std::fs::File::create(&file.path).unwrap();
    for len in [0, upload::MAX_FILE_BYTES + 1] {
        handle.set_len(len).unwrap();
        assert!(ch.send(&target, message.clone()).await.is_err());
    }
    handle.set_len(1).unwrap();
    message.attachments.push(file.clone());
    assert!(ch.send(&target, message).await.is_err());
    assert!(requests.is_empty());
}
