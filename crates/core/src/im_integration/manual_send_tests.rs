use super::*;
use axum::{routing::post, Json, Router};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn failed_feishu_credentials_do_not_replace_a_working_webhook() {
    let dir = tempfile::tempdir().unwrap();
    let paths = crate::runtime::RuntimePaths::new(dir.path().to_owned()).unwrap();
    let manager = ImIntegrationManager::new(paths.open_database().unwrap());
    let mut config = ImPlatformConfig {
        webhook_url: "https://example.invalid/hook".into(),
        token: String::new(),
        extra: None,
    };
    manager
        .connect_platform("feishu", config.clone())
        .await
        .unwrap();
    config.webhook_url.clear();
    config.extra = Some(HashMap::from([("app_id".into(), "fixture".into())]));
    assert!(manager.connect_platform("feishu", config).await.is_err());
    assert_eq!(
        manager.get_connection("feishu").await.unwrap().status,
        "connected"
    );
    let restored = ImIntegrationManager::new(paths.open_database().unwrap());
    restored.initialize().await.unwrap();
    let saved = restored.get_connection("feishu").await.unwrap();
    assert_eq!(saved.config.webhook_url, "https://example.invalid/hook");
}

#[tokio::test]
async fn webhook_sends_reject_chat_ids_before_posting_and_check_service_codes() {
    let dir = tempfile::tempdir().unwrap();
    let paths = crate::runtime::RuntimePaths::new(dir.path().to_owned()).unwrap();
    let manager = ImIntegrationManager::new(paths.open_database().unwrap());
    let posts = Arc::new(AtomicUsize::new(0));
    let count = posts.clone();
    let app = Router::new().route(
        "/",
        post(move || async move {
            let code = count.fetch_add(1, Ordering::SeqCst) % 2;
            Json(json!({"code":code, "errcode":code}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let webhook_url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for platform in ["feishu", "wechat", "dingtalk"] {
        let config = ImPlatformConfig {
            webhook_url: webhook_url.clone(),
            token: String::new(),
            extra: None,
        };
        let conn = manager.connect_platform(platform, config).await.unwrap();
        assert_eq!(conn.status, "connected");
        let before = posts.load(Ordering::SeqCst);
        let result = manager
            .send_message(platform, "some-other-room", "test")
            .await;
        assert_eq!(
            posts.load(Ordering::SeqCst),
            before,
            "{platform} posted to the wrong room"
        );
        assert!(result.unwrap_err().to_string().contains("webhook"));
        manager.send_message(platform, "", "test").await.unwrap();
        assert!(manager.send_message(platform, "", "test").await.is_err());
    }
    assert_eq!(posts.load(Ordering::SeqCst), 6);
    server.abort();
}
