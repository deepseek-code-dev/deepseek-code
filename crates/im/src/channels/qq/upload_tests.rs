use super::*;
use crate::channel::{Attachment, AttachmentKind};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Redirect};
use axum::{Json, Router};
use md5::{Digest, Md5};
use sha1::Sha1;

type Calls = Arc<std::sync::Mutex<Vec<(String, Value)>>>;

async fn setup(dir: &tempfile::TempDir) -> (QqChannel, Calls) {
    let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let ch = QqChannel::with_endpoints(state.clone(), &base, "unused", "unused").unwrap();
    state
        .save_account(AccountRecord {
            channel_id: "qq".into(),
            account_id: "app".into(),
            display_name: None,
            data: json!({"account_id":"app","app_secret":"unused"}),
            updated_at: Utc::now(),
        })
        .await
        .unwrap();
    ch.tokens.lock().await.insert(
        "app".into(),
        ("fixture".into(), Instant::now() + Duration::from_secs(3600)),
    );
    let calls: Calls = Arc::default();
    let router = Router::new()
        .fallback(handle)
        .layer(DefaultBodyLimit::max(6 * 1024 * 1024))
        .with_state((base, calls.clone()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (ch, calls)
}

async fn handle(
    State((base, record)): State<(String, Calls)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    data: Bytes,
) -> axum::response::Response {
    let path = uri.path();
    if method == Method::PUT {
        assert!(!headers.contains_key("authorization"));
        record.lock().unwrap().push((
            path.into(),
            json!({"len":data.len(),"md5":hex::encode(Md5::digest(&data))}),
        ));
        if path.ends_with("/redirect") {
            return Redirect::temporary("/unexpected").into_response();
        }
        return StatusCode::OK.into_response();
    }
    assert_eq!(method, Method::POST);
    assert_eq!(headers["authorization"], "QQBot fixture");
    let body: Value = serde_json::from_slice(&data).unwrap();
    record.lock().unwrap().push((path.into(), body.clone()));
    let value = match path.rsplit('/').next().unwrap() {
        "upload_prepare" => {
            let len: u64 = body["file_size"].as_str().unwrap().parse().unwrap();
            let n = 5 * 1024 * 1024_u64;
            let parts: Vec<_> = (0..len.div_ceil(n))
                .map(|i| {
                    let mut url = format!("{base}/part/{i}?sig=private");
                    if path.contains("/REDIRECT/") {
                        url = format!("{base}/redirect");
                    }
                    if path.contains("/BADPLAN/") && i == 1 {
                        url = "https://qq.com.invalid/private".into();
                    }
                    json!({"index":i, "presigned_url":url, "block_size":n.min(len-i*n).to_string()})
                })
                .collect();
            json!({"upload_id":"task1","block_size":n.to_string(),"parts":parts})
        }
        "upload_part_finish" => json!({}),
        "files" if path.contains("/MISSING/") => json!({"file_uuid":"not_a_receipt"}),
        "files" if path.contains("/DENIED/") => json!({"code":850019,"message":"private"}),
        "files" => json!({"file_info":"media-handle","ttl":300}),
        "messages" if path.contains("/LIMIT/") => json!({"code":40034100}),
        "messages" if path.contains("/STALE/") => json!({"code":40034005}),
        "messages" if path.contains("/NORECEIPT/") => json!({}),
        "messages" if path.contains("/REFUSED/") => json!({"code":40034105,"message":"private"}),
        "messages" if path.contains("/PARTIAL/") && body["msg_type"] != 7 => {
            json!({"code":40034100})
        }
        "messages" => json!({"id":if body["msg_type"]==7 {"media-id"} else {"text-id"}}),
        _ => panic!("unexpected request"),
    };
    Json(value).into_response()
}

fn target(chat: &str) -> ChatTarget {
    ChatTarget {
        channel_id: "qq".into(),
        account_id: "app".into(),
        chat_id: chat.into(),
        thread_id: None,
    }
}

fn message(dir: &tempfile::TempDir, name: &str) -> OutboundMessage {
    let path = dir.path().join(name);
    std::fs::write(&path, b"a\x00\xff").unwrap();
    let mut msg = OutboundMessage::attachment(
        Attachment {
            kind: AttachmentKind::from_path(&path),
            path,
            filename: name.into(),
            mime_type: None,
            transcript: None,
        },
        None,
    );
    msg.proactive = true;
    msg
}

#[tokio::test]
async fn private_media_requires_a_handle_and_message_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let (ch, calls) = setup(&dir).await;
    assert!(ch.capabilities().supports_media_send);
    for (name, kind) in [
        ("a.PNG", 1),
        ("a.jpeg", 1),
        ("a.gif", 1),
        ("a.mp4", 2),
        ("a.silk", 3),
        ("a.mp3", 3),
        ("a.ogg", 3),
        ("报告.zip", 4),
    ] {
        let sent = ch
            .send(&target("user:ME"), message(&dir, name))
            .await
            .unwrap();
        assert_eq!(sent.message_id, "media-id");
        let req = std::mem::take(&mut *calls.lock().unwrap());
        assert_eq!(
            req,
            vec![
                (
                    "/v2/users/ME/files".into(),
                    json!({"srv_send_msg":false,"file_type":kind,"file_name":name,"file_data":"YQD/"})
                ),
                (
                    "/v2/users/ME/messages".into(),
                    json!({"msg_type":7,"media":{"file_info":"media-handle"}})
                ),
            ]
        );
    }
}

#[tokio::test]
async fn direct_upload_switches_to_parts_above_three_mib() {
    let dir = tempfile::tempdir().unwrap();
    let (ch, calls) = setup(&dir).await;
    let msg = message(&dir, "boundary.zip");
    let file = std::fs::File::create(&msg.attachments[0].path).unwrap();
    file.set_len(3 * 1024 * 1024).unwrap();
    ch.send(&target("ME"), msg.clone()).await.unwrap();
    let direct = std::mem::take(&mut *calls.lock().unwrap());
    assert_eq!(direct[0].0, "/v2/users/ME/files");
    assert_eq!(
        direct[0].1["file_data"].as_str().unwrap().len(),
        4 * 1024 * 1024
    );
    file.set_len(3 * 1024 * 1024 + 1).unwrap();
    ch.send(&target("ME"), msg).await.unwrap();
    let parts = calls.lock().unwrap();
    assert_eq!(parts[0].0, "/v2/users/ME/upload_prepare");
    assert_eq!(parts[1].1["len"], 3 * 1024 * 1024 + 1);
    assert_eq!(parts.len(), 5);
}

#[tokio::test]
async fn group_parts_are_scoped_checked_and_sent_before_the_comment() {
    let dir = tempfile::tempdir().unwrap();
    let (ch, calls) = setup(&dir).await;
    let mut msg = message(&dir, "clip.mp4");
    msg.text = "说明".into();
    msg.proactive = false;
    let n = 5 * 1024 * 1024;
    let bytes = vec![0x37; 2 * n + 13];
    std::fs::write(&msg.attachments[0].path, &bytes).unwrap();
    let group = target("group:ROOM");
    ch.windows.lock().await.insert(
        ("app".into(), group.chat_id.clone()),
        ReplyWindow {
            msg_id: "in".into(),
            scope: Scope::Group,
            received: Instant::now(),
            used: 1,
        },
    );
    assert_eq!(ch.send(&group, msg).await.unwrap().message_id, "media-id");
    let req = calls.lock().unwrap();
    assert_eq!(req.len(), 10);
    assert_eq!(req[0].0, "/v2/groups/ROOM/upload_prepare");
    assert_eq!(
        req[0].1["md5_10m"],
        hex::encode(Md5::digest(&bytes[..10_002_432]))
    );
    assert_eq!(req[0].1["sha1"], hex::encode(Sha1::digest(&bytes)));
    assert_eq!(req[0].1["md5"], hex::encode(Md5::digest(&bytes)));
    for (i, part) in bytes.chunks(n).enumerate() {
        let hash = hex::encode(Md5::digest(part));
        assert_eq!(
            req[i * 2 + 1],
            (format!("/part/{i}"), json!({"len":part.len(),"md5":hash}))
        );
        assert_eq!(
            req[i * 2 + 2],
            (
                "/v2/groups/ROOM/upload_part_finish".into(),
                json!({"part_index":i,"upload_id":"task1","md5":hash,"block_size":part.len().to_string()})
            )
        );
    }
    assert_eq!(
        req[7],
        (
            "/v2/groups/ROOM/files".into(),
            json!({"file_type":2,"file_name":"clip.mp4","srv_send_msg":false,"upload_id":"task1"})
        )
    );
    assert_eq!(
        req[8],
        (
            "/v2/groups/ROOM/messages".into(),
            json!({"msg_type":7,"media":{"file_info":"media-handle"},"msg_id":"in","msg_seq":2})
        )
    );
    assert_eq!(req[9].0, req[8].0);
    assert_eq!(req[9].1["msg_seq"], 3);
    assert_eq!(req[9].1["markdown"]["content"], "说明");
}

#[tokio::test]
async fn failures_do_not_send_the_comment_or_retry_a_delivered_file() {
    let dir = tempfile::tempdir().unwrap();
    let (ch, calls) = setup(&dir).await;
    for (chat, reason, count) in [
        ("DENIED", "850019", 1),
        ("MISSING", "file_info", 1),
        ("NORECEIPT", "missing", 2),
        ("REFUSED", "40034105", 2),
        ("LIMIT", "40034100", 2),
        ("PARTIAL", "already sent", 3),
        ("BADPLAN", "untrusted", 1),
        ("REDIRECT", "307", 2),
    ] {
        let mut msg = message(&dir, "report.zip");
        msg.text = "说明".into();
        if matches!(chat, "BADPLAN" | "REDIRECT") {
            std::fs::File::create(&msg.attachments[0].path)
                .unwrap()
                .set_len(6 * 1024 * 1024)
                .unwrap();
        }
        let err = ch.send(&target(chat), msg).await.unwrap_err();
        assert_eq!(
            matches!(err, ImError::ReplyWindowClosed(_)),
            chat == "LIMIT"
        );
        assert!(err.to_string().contains(reason), "{err}");
        assert!(!err.to_string().contains("private"));
        assert_eq!(std::mem::take(&mut *calls.lock().unwrap()).len(), count);
    }
}

#[tokio::test]
async fn invalid_uploads_and_closed_reply_windows_do_not_contact_qq() {
    let dir = tempfile::tempdir().unwrap();
    let (ch, calls) = setup(&dir).await;
    let mut msg = message(&dir, "report.zip");
    for id in ["group:", "user:../x", "x?query", "group:G,other"] {
        assert!(ch.send(&target(id), msg.clone()).await.is_err());
    }
    let handle = std::fs::File::create(&msg.attachments[0].path).unwrap();
    for len in [0, upload::MAX_FILE_BYTES + 1] {
        handle.set_len(len).unwrap();
        assert!(ch.send(&target("ME"), msg.clone()).await.is_err());
    }
    handle.set_len(1).unwrap();
    msg.proactive = false;
    assert!(matches!(
        ch.send(&target("ME"), msg.clone()).await,
        Err(ImError::ReplyWindowClosed(_))
    ));
    msg.proactive = true;
    msg.attachments.push(msg.attachments[0].clone());
    assert!(ch.send(&target("ME"), msg).await.is_err());
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn qq_pending_files_keep_their_order_and_expiry_across_reply_windows() {
    use crate::hub::ImHub;
    let dir = tempfile::tempdir().unwrap();
    let (ch, calls) = setup(&dir).await;
    let chat = target("user:ME");
    let key = (chat.account_id.clone(), chat.chat_id.clone());
    let created_at = Utc::now() - chrono::Duration::hours(1);
    for name in ["gone", "first", "second", "third"] {
        let file = dir.path().join(name);
        if name != "gone" {
            std::fs::write(&file, name).unwrap();
        }
        ch.state
            .enqueue_pending_notification(PendingNotification {
                id: name.into(),
                target: target("ME"),
                text: name.into(),
                file_path: Some(file),
                created_at,
            })
            .await
            .unwrap();
    }
    for (id, used, names) in [("a", 1, vec!["first"]), ("b", 0, vec!["second", "third"])] {
        ch.windows.lock().await.insert(
            key.clone(),
            ReplyWindow {
                msg_id: id.into(),
                scope: Scope::User,
                received: Instant::now(),
                used,
            },
        );
        ImHub::flush_pending_notifications(&ch.state, &ch, &chat)
            .await
            .unwrap();
        let req = std::mem::take(&mut *calls.lock().unwrap());
        assert_eq!(req.len(), 3 * names.len());
        for (idx, name) in names.iter().enumerate() {
            let file = &req[3 * idx].1;
            let media = &req[3 * idx + 1].1;
            let caption = &req[3 * idx + 2].1;
            assert_eq!(file["file_name"], *name);
            assert_eq!(media["msg_id"], id);
            assert_eq!(media["msg_seq"], used + 2 * idx as u32 + 1);
            assert_eq!(caption["markdown"]["content"], *name);
        }
        let remaining = ch.state.read(|s| s.pending_notifications.clone()).await;
        assert_eq!(remaining.len(), if id == "a" { 2 } else { 0 });
        assert!(remaining
            .iter()
            .all(|n| n.created_at == created_at && n.target == chat));
    }
}

#[tokio::test]
async fn passive_refusal_requeues_only_a_confirmed_window_error() {
    let dir = tempfile::tempdir().unwrap();
    let (ch, _) = setup(&dir).await;
    for chat in ["STALE", "REFUSED", "NORECEIPT"] {
        ch.windows.lock().await.insert(
            ("app".into(), format!("user:{chat}")),
            ReplyWindow {
                msg_id: "message".into(),
                scope: Scope::User,
                received: Instant::now(),
                used: 0,
            },
        );
        let mut msg = message(&dir, "file");
        msg.proactive = false;
        let err = ch.send(&target(chat), msg).await.unwrap_err();
        assert_eq!(
            matches!(err, ImError::ReplyWindowClosed(_)),
            chat == "STALE"
        );
    }
}
