#![cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use deepseek_code_core::runtime::RuntimePaths;
use deepseek_code_server::bridge::BridgeServer;
use tower::ServiceExt;

#[tokio::test]
async fn tts_validates_before_loading_and_reports_unavailable_storage() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().to_owned()).unwrap();
    let server = BridgeServer::new(dir.path().to_owned(), paths.open_database().unwrap());
    let app = server.tenant_router(false, None, false).await;
    let cache = paths.layout().cache_dir("tts");
    let get = |query: &str| {
        app.clone().oneshot(
            Request::get(format!("/api/tts{query}"))
                .body(Body::empty())
                .unwrap(),
        )
    };
    for query in ["", "?input=+%20", &format!("?input={}", "a".repeat(501))] {
        assert_eq!(get(query).await.unwrap().status(), StatusCode::BAD_REQUEST);
    }
    assert!(!cache.exists());

    // A file blocking the cache directory makes initialization fail before any network I/O.
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(&cache, "blocked").unwrap();
    let response = get("?input=%E4%BD%A0%E5%A5%BD+Rust").await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(std::fs::read_to_string(cache).unwrap(), "blocked");
}
