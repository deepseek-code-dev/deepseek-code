use super::*;
use crate::channel::ChatTarget;
use crate::state::AccountRecord;
use axum::{
    extract::{Path, Query},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect},
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// More than any disk holds.
const HUGE: u64 = 1 << 60;

fn remote(source: Source) -> RemoteFile {
    RemoteFile::from_metadata(source, Some("../../..\\a\n.png"), Some("image/png"), None)
}

fn message(channel: &str) -> InboundMessage {
    InboundMessage {
        message_id: "m1".into(),
        target: ChatTarget {
            channel_id: channel.into(),
            account_id: "bot".into(),
            chat_id: "u".into(),
            thread_id: None,
        },
        sender_id: "u".into(),
        sender_name: None,
        text: "caption".into(),
        attachments: vec![],
        quote_message_id: None,
        quote_text: None,
        timestamp: Utc::now(),
        is_group: false,
        mentioned_bot: true,
    }
}

#[test]
fn exact_origins_and_safe_names() {
    for raw in [
        "https://files.slack.com.example.org/files-pri/x",
        "http://files.slack.com/files-pri/x",
        "https://files.slack.com@evil.invalid/files-pri/x",
        "https://user@files.slack.com/files-pri/x",
        "https://files.slack.com:444/files-pri/x",
        "https://files.slack.com/files-pri/../other",
        "http://localhost/x",
        "https://127.0.0.1/x",
        "file:///etc/hosts",
        "https://notqpic.cn/x",
        "https://multimedia.nt.qq.com.evil.invalid/x",
        "//gchat.qpic.cn@evil.invalid/x",
    ] {
        assert!(slack_url(raw).is_err() && qq_url(raw).is_err(), "{raw}");
    }
    assert_eq!(qq_url("//gchat.qpic.cn/x").unwrap().scheme(), "https");
    assert!(qq_url("https://multimedia.nt.qq.com.cn/download?key=123").is_ok());
    assert_eq!(sanitize_filename("..\\a/../测\n试.txt"), "测_试.txt");
    assert_eq!(sanitize_filename(".."), "attachment.bin");
    assert!(sanitize_filename(&"多".repeat(200)).len() <= 160);
    let file = remote(Source::Qq("https://gchat.qpic.cn/x?key=SECRET".into()));
    assert!(!format!("{file:?}").contains("SECRET"));
}

async fn peer(app: Router) -> Url {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

#[tokio::test]
async fn three_platforms_resolve_metadata_and_use_only_their_own_auth() {
    let dir = tempfile::tempdir().unwrap();
    let mut inbox = Inbox::new(dir.path().join("im"));
    let state = ImStateStore::open(dir.path().join("state.json")).unwrap();
    let app = Router::new()
        .route("/botfixture/getFile", post(|Json(input): Json<Value>| async move {
            let id = input["file_id"].as_str().unwrap();
            let status = if id == "gone" { StatusCode::BAD_REQUEST } else { StatusCode::OK };
            (status, Json(match id {
                "bad" => json!({"ok":true,"result":{"file_path":"../SECRET"}}),
                "gone" => json!({"ok":false,"error_code":400,"description":"SECRET"}),
                "huge" => json!({"ok":true,"result":{"file_path":"photos/x.jpg","file_size":HUGE}}),
                "good" => json!({"ok":true,"result":{"file_path":"photos/x.jpg","file_size":4}}),
                _ => panic!(),
            }))
        }))
        .route("/file/botfixture/photos/x.jpg", get(|headers: HeaderMap| async move {
            assert!(!headers.contains_key("authorization"));
            "DATA"
        }))
        .route("/api/files.info", get(|headers: HeaderMap, Query(q): Query<HashMap<String,String>>| async move {
            assert_eq!(headers["authorization"], "Bearer fixture");
            Json(match &q["file"][..] {
                "F1" => json!({"ok":true,"file":{"id":"F1","name":"voice.ogg","mimetype":"audio/ogg","url_private":"https://files.slack.com/files-pri/F1"}}),
                "F2" => json!({"ok":true,"file":{"id":"F2","url_private":"https://evil.invalid/SECRET"}}),
                _ => json!({"ok":false,"error":"missing_scope","needed":"SECRET"}),
            })
        }))
        .route("/files-pri/{id}", get(|headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer fixture");
            "DATA"
        }))
        .route("/download", get(|headers: HeaderMap| async move {
            assert!(!headers.contains_key("authorization"));
            "DATA"
        }));
    inbox.mock_origin = Some(peer(app).await);
    for channel in ["telegram", "slack", "qq"] {
        state
            .save_account(AccountRecord {
                channel_id: channel.into(),
                account_id: "bot".into(),
                display_name: None,
                data: json!({"bot_token":"fixture","app_token":"not-for-files"}),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();
        let files = match channel {
            "telegram" => ["bad", "gone", "huge", "good"]
                .map(|id| remote(Source::Telegram(id.into())))
                .to_vec(),
            "slack" => ["F1", "F2", "F3", "F4"]
                .map(|id| {
                    remote(Source::Slack {
                        id: id.into(),
                        url: (id == "F4").then(|| "https://files.slack.com/files-pri/F4".into()),
                    })
                })
                .to_vec(),
            _ => vec![remote(Source::Qq(
                "//gchat.qpic.cn/download?key=SECRET".into(),
            ))],
        };
        let mut msg = message(channel);
        let error = inbox
            .receive(&state, "s1", &mut msg, files)
            .await
            .unwrap_or_default();
        assert!(!error.contains("SECRET") && !error.contains("fixture"));
        match channel {
            "telegram" => {
                assert!(error.contains("过期") && error.contains("磁盘空间不足") && error.contains("无效"))
            }
            "slack" => {
                assert!(error.contains("files:read") && error.contains("无效"));
                assert_eq!(msg.attachments[0].kind, AttachmentKind::Audio);
            }
            _ => assert!(error.is_empty()),
        }
        assert_eq!(msg.text, "caption");
        assert_eq!(
            msg.attachments.len(),
            if channel == "slack" { 2 } else { 1 }
        );
        for file in msg.attachments {
            assert_eq!(
                file.path.parent().unwrap(),
                inbox.directory.canonicalize().unwrap().join("s1/attachments")
            );
            assert_eq!(fs::read(&file.path).unwrap(), b"DATA");
            assert!(matches!(file.filename.as_str(), "a_.png" | "voice.ogg"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    file.path.metadata().unwrap().permissions().mode() & 0o077,
                    0
                );
            }
        }
    }
    assert_eq!(fs::read_dir(inbox.directory.join("s1/attachments")).unwrap().count(), 4);
}

#[tokio::test]
async fn rejects_redirects_and_cleans_partial_streams_even_on_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let mut inbox = Inbox::new(dir.path().join("im"));
    let state = ImStateStore::open(dir.path().join("state.json")).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let app = Router::new().route(
        "/{path}",
        get(move |Path(path): Path<String>| {
            count.fetch_add(1, Ordering::SeqCst);
            async move {
                match path.as_str() {
                    "redirect" => Redirect::temporary("/trap").into_response(),
                    "expired" => (StatusCode::GONE, "SECRET").into_response(),
                    "denied" => (StatusCode::FORBIDDEN, "SECRET").into_response(),
                    "stall" | "chunked" => {
                        use futures::{stream, StreamExt};
                        let data = stream::iter([Ok::<_, std::io::Error>(
                            bytes::Bytes::from_static(b"1234"),
                        )]);
                        if path == "stall" {
                            axum::body::Body::from_stream(data.chain(stream::pending()))
                                .into_response()
                        } else {
                            axum::body::Body::from_stream(data).into_response()
                        }
                    }
                    _ => "short".into_response(),
                }
            }
        }),
    );
    inbox.mock_origin = Some(peer(app).await);
    let file = |path: &str| {
        remote(Source::Qq(format!(
            "https://gchat.qpic.cn/{path}?key=SECRET"
        )))
    };
    let mut short = file("short");
    short.size = Some(10);
    let mut too_big = file("never");
    too_big.size = Some(HUGE);
    let mut msg = message("qq");
    let error = inbox
        .receive(
            &state,
            "s1",
            &mut msg,
            vec![
                file("redirect"),
                file("denied"),
                file("expired"),
                short,
                too_big,
            ],
        )
        .await
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 4);
    assert_eq!(msg.attachments.len(), 0);
    for part in ["跳转", "拒绝", "过期", "中断", "磁盘空间不足"] {
        assert!(error.contains(part), "{error}");
    }
    assert!(!error.contains("SECRET"));
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    // A file of unknown size stops when the disk fills up.
    inbox.room = Some(DISK_RESERVE + 3);
    let result = inbox.download(&client, "qq", None, file("chunked"), &inbox.directory.join("s1/attachments")).await;
    assert_eq!(result.unwrap_err(), Failure::NoSpace);
    inbox.room = None;
    let folder = inbox.directory.join("s1/attachments");
    let stalled = inbox.download(&client, "qq", None, file("stall"), &folder);
    assert!(tokio::time::timeout(Duration::from_millis(500), stalled)
        .await
        .is_err());
    assert_eq!(fs::read_dir(inbox.directory.join("s1/attachments")).unwrap().count(), 0);
    let error = inbox
        .receive(&state, "s1", &mut msg, vec![file("ok"); MAX_FILES + 1])
        .await
        .unwrap();
    assert!(error.contains("10"));
    assert_eq!(msg.attachments.len(), MAX_FILES);
    assert_eq!(hits.load(Ordering::SeqCst), 6 + MAX_FILES);
}

#[tokio::test]
async fn download_timeout_is_reported_without_remote_details() {
    let dir = tempfile::tempdir().unwrap();
    let state = ImStateStore::open(dir.path().join("state.json")).unwrap();
    let mut inbox = Inbox::new(dir.path().join("im"));
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    inbox.mock_origin = Some(
        peer(Router::new().route(
            "/stall",
            get(move || async move {
                tx.send(()).await.unwrap();
                std::future::pending::<String>().await
            }),
        ))
        .await,
    );
    let mut msg = message("qq");
    let files = vec![remote(Source::Qq(
        "https://gchat.qpic.cn/stall?key=SECRET".into(),
    ))];
    let (notice, _) = tokio::join!(inbox.receive(&state, "s1", &mut msg, files), async {
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(IDLE_TIMEOUT + Duration::from_secs(1)).await;
    });
    let notice = notice.unwrap();
    assert!(notice.contains("超时") && !notice.contains("SECRET"));
    assert_eq!(msg.text, "caption");
    assert!(msg.attachments.is_empty() && !inbox.directory.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_cannot_redirect_the_download_directory() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let state = ImStateStore::open(dir.path().join("state.json")).unwrap();
    let data = dir.path().join("data");
    std::os::unix::fs::symlink(outside.path(), &data).unwrap();
    let mut inbox = Inbox::new(data.join("im"));
    inbox.mock_origin = Some(peer(Router::new().route("/x", get(|| async { "data" }))).await);
    let mut msg = message("qq");
    let files = vec![remote(Source::Qq("https://gchat.qpic.cn/x".into()))];
    let notice = inbox.receive(&state, "s1", &mut msg, files).await.unwrap();
    assert!(notice.contains("无法保存"));
    assert!(msg.attachments.is_empty());
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn only_large_files_that_will_be_fetched_are_announced() {
    let sized = |size| {
        let mut file = remote(Source::Qq(String::new()));
        file.size = size;
        file
    };
    for quiet in [vec![], vec![sized(None)], vec![sized(Some(SLOW_SIZE))]] {
        assert!(slow_notice(&quiet).is_none());
    }
    let mut named = sized(Some(SLOW_SIZE));
    named.name = "lesson.mp3".into();
    let notice = slow_notice(&[named, sized(Some(1))]).unwrap();
    assert!(notice.contains("lesson.mp3") && notice.contains("21 MiB"), "{notice}");
}
