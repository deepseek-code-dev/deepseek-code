use super::*;
use crate::channel::{Attachment, AttachmentKind};
use crate::state::AccountRecord;

#[test]
fn no_delivery_receipt_for_errors_or_rejected_recipient() {
    let body = json!({"processQueryKey":"accepted", "invalidStaffIdList":[]});
    assert_eq!(message_id(&body).unwrap(), "accepted");
    for field in [
        "invalidStaffIdList",
        "flowControlledStaffIdList",
        "filteredStaffIdList",
    ] {
        let mut rejected = body.clone();
        rejected[field] = json!(["private-staff-id"]);
        let err = message_id(&rejected).unwrap_err().to_string();
        assert!(err.contains(field));
        assert!(!err.contains("private-staff-id"));
    }
    assert!(message_id(&json!({})).is_err());
    assert!(message_id(&json!({"processQueryKey":" "})).is_err());
    assert!(check_response("send", StatusCode::FORBIDDEN, &body).is_err());
    let error = json!({"code":"Forbidden.AccessDenied", "message":"private detail"});
    let err = check_response("send", StatusCode::OK, &error).unwrap_err();
    assert!(err.to_string().contains("Forbidden.AccessDenied"));
    assert!(!err.to_string().contains("private detail"));
    for action in ["upload", "webhook"] {
        assert!(check_response(action, StatusCode::OK, &json!({"errcode":0})).is_ok());
        assert!(check_response(action, StatusCode::OK, &json!({"errcode":310000})).is_err());
        assert!(check_response(action, StatusCode::OK, &json!({})).is_err());
    }
}

#[test]
fn reply_targets_distinguish_staff_from_group_conversations() {
    let dir = tempfile::tempdir().unwrap();
    let store = ImStateStore::open(dir.path().join("state.json")).unwrap();
    let channel = DingTalkChannel::new(Arc::new(store)).unwrap();
    let mut event = json!({"text":{"content":"/help"},"conversationType":"1",
        "conversationId":"cidABC==","senderStaffId":"employee"});
    let dm = channel.parse_webhook_event("bot", &event).unwrap();
    assert!(!dm.is_group);
    assert_eq!(dm.target.chat_id, "employee");
    assert_eq!(
        destination(&dm.target.chat_id).unwrap(),
        ("oToMessages/batchSend", json!({"userIds":["employee"]}))
    );
    event["senderStaffId"] = Value::Null;
    assert!(channel.parse_webhook_event("bot", &event).is_none());
    event["conversationType"] = json!("2");
    let group = channel.parse_webhook_event("bot", &event).unwrap();
    assert!(group.is_group);
    assert_eq!(group.target.chat_id, "group:cidABC==");
    assert_eq!(
        destination(&group.target.chat_id).unwrap(),
        (
            "groupMessages/send",
            json!({"openConversationId":"cidABC=="})
        )
    );
    assert!(destination("group:").is_err());
    assert!(destination("user:group:cidABC==").is_err());
}

#[tokio::test]
async fn webhook_attachment_never_degrades_to_caption() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
    store
        .save_account(AccountRecord {
            channel_id: "dingtalk".into(),
            account_id: "webhook".into(),
            display_name: None,
            updated_at: Utc::now(),
            data: json!({"app_key":"", "app_secret":"", "webhook_url":"not-a-url"}),
        })
        .await
        .unwrap();
    let channel = DingTalkChannel::new(store).unwrap();
    let target = ChatTarget {
        channel_id: "dingtalk".into(),
        account_id: "webhook".into(),
        chat_id: "label".into(),
        thread_id: None,
    };
    let msg = OutboundMessage {
        text: "caption".into(),
        attachments: vec![Attachment {
            kind: AttachmentKind::File,
            path: dir.path().join("absent.pdf"),
            filename: "absent.pdf".into(),
            mime_type: None,
            transcript: None,
        }],
        ..Default::default()
    };
    let err = channel.send(&target, msg).await.unwrap_err();
    assert!(err.to_string().contains("webhooks cannot upload"));
}
