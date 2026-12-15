use super::*;

const API: &str = "https://example.org/api";
const LIST: &str =
    "https://api.cloudflare.com/client/v4/accounts/0123456789abcdef0123456789abcdef/pages/projects";

fn entry(target: &str, operations: &[&str]) -> Entry {
    Entry {
        target: target.into(),
        operations: operations.iter().map(|s| s.to_string()).collect(),
        ..Entry::default()
    }
}

fn secret() -> Secret {
    Secret {
        username: Zeroizing::new("bob".into()),
        value: Zeroizing::new("test-key".into()),
    }
}

fn http(method: &str, url: &str, body: Option<Value>) -> Action {
    Action::Request {
        method: method.into(),
        url: url.into(),
        body,
    }
}

fn exec(operation: &str, project: Option<&str>) -> Action {
    Action::Exec {
        operation: operation.into(),
        project: project.map(str::to_string),
    }
}

#[test]
fn storage_only_is_not_a_grant() {
    for kind in [Kind::SshKey, Kind::Database, Kind::Bearer] {
        for target in ["", "db.example.org"] {
            let mut item = entry(target, &[]);
            item.kind = kind;
            validate(&item).unwrap();
            assert!(authorize(&item, &http("GET", target, None)).is_err());
        }
        let mut item = entry("db:secret@host", &[]);
        item.kind = kind;
        assert!(validate(&item).is_err());
        if kind != Kind::Bearer {
            item.target = API.into();
            item.operations.push("GET".into());
            assert!(validate(&item).is_err());
        }
    }
}

#[test]
fn reject_ambiguous_or_sensitive_targets_even_without_operations() {
    for target in [
        "http://example.org/api",
        "https://bob:test-key@example.org/api",
        "https://@example.org/api",
        "https://example.org/api?token=test-key",
        "https://example.org/api#test-key",
        "https://example.org/\napi",
        "https://example.org/\u{202e}api",
        "https://example.org/%0d%0a",
        "https://example.org/foo/../api",
        "https://example.org\\api",
    ] {
        for ops in [&[][..], &["GET"][..]] {
            let err = validate(&entry(target, ops)).unwrap_err();
            assert!(!format!("{err:?}").contains("test-key"));
        }
    }
}

#[test]
fn exact_method_url_and_action_type_are_required() {
    for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
        let item = entry(API, &[method]);
        authorize(&item, &http(method, API, None)).unwrap();
        assert!(authorize(&item, &exec(method, None)).is_err());
        for suffix in ["/", "?", "/child", "#fragment"] {
            assert!(authorize(&item, &http(method, &format!("{API}{suffix}"), None)).is_err());
        }
    }
    let item = entry(API, &["GET", "POST"]);
    assert!(authorize(&item, &http("DELETE", API, None)).is_err());
    assert!(authorize(&item, &http("GET", API, Some(json!({})))).is_err());
    assert!(authorize(&item, &http("POST", API, Some(json!("x".repeat(MAX_BODY))))).is_err());
    for op in ["get", "CONNECT", "pages.list", "shell"] {
        assert!(validate(&entry(API, &[op])).is_err());
    }
}

#[test]
fn credentials_go_only_in_the_fixed_sensitive_header() {
    let client = Client::new();
    let action = http("POST", API, Some(json!({"X-Other": "no"})));
    for (kind, header, expected) in [
        (Kind::Bearer, "authorization", "Bearer test-key"),
        (Kind::OAuth, "authorization", "Bearer test-key"),
        (Kind::Basic, "authorization", "Basic Ym9iOnRlc3Qta2V5"),
        (Kind::ApiKey, "x-api-key", "test-key"),
    ] {
        let mut item = entry(API, &["POST"]);
        item.kind = kind;
        let req = request(&client, &item, &action, &secret()).unwrap();
        assert_eq!(req.headers()[header], expected);
        assert!(req.headers()[header].is_sensitive());
        assert!(!req.headers().contains_key("X-Other"));
        assert_eq!(req.url().as_str(), API);
        let mut injected = secret();
        injected.value.push_str("\r\nX-Other: yes");
        let err = request(&client, &item, &action, &injected).unwrap_err();
        assert!(!format!("{err:?}").contains("test-key"));
    }
}

#[test]
fn pages_grants_cannot_cross_targets_or_use_generic_http() {
    let target = format!("{LIST}/docs");
    let item = entry(&target, &["pages.deploy"]);
    for project in [None, Some("other"), Some("docs/../other"), Some("Docs")] {
        assert!(authorize(&item, &exec("pages.deploy", project)).is_err());
    }
    assert!(authorize(&item, &exec("pages.create", Some("docs"))).is_err());
    assert!(authorize(&item, &http("pages.deploy", &target, None)).is_err());
    assert!(authorize(
        &entry(LIST, &["pages.list"]),
        &exec("pages.list", Some("docs"))
    )
    .is_err());
    for invalid in [
        entry(&target, &["pages.list"]),
        entry(LIST, &["pages.create"]),
        entry(LIST, &["GET"]),
        entry(&target, &["pages.deploy", "POST"]),
        entry(&target.replace(".com/", ".com.example/"), &["pages.deploy"]),
        entry(&target.replace("0123", "g123"), &["pages.deploy"]),
        entry(&format!("{target}/deployments"), &["pages.deploy"]),
        Entry {
            kind: Kind::ApiKey,
            ..item
        },
    ] {
        assert!(validate(&invalid).is_err());
    }
}

#[test]
fn pages_requests_have_fixed_routes_and_payloads() {
    let client = Client::new();
    let build = |url, op, project| {
        request(&client, &entry(url, &[op]), &exec(op, project), &secret()).unwrap()
    };
    let list = build(LIST, "pages.list", None);
    assert_eq!(list.method(), Method::GET);
    assert_eq!(list.url().as_str(), LIST);
    let target = format!("{LIST}/docs");
    let create = build(&target, "pages.create", Some("docs"));
    assert_eq!(create.method(), Method::POST);
    assert_eq!(create.url().as_str(), LIST);
    assert_eq!(
        serde_json::from_slice::<Value>(create.body().unwrap().as_bytes().unwrap()).unwrap(),
        json!({"name":"docs", "production_branch":"main"})
    );
    let deploy = build(&target, "pages.deploy", Some("docs"));
    assert_eq!(deploy.method(), Method::POST);
    assert_eq!(deploy.url().as_str(), format!("{target}/deployments"));
    assert!(deploy.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("multipart/form-data; boundary="));
}

#[tokio::test]
async fn responses_never_forward_arbitrary_headers_bodies_or_errors() {
    let response = |status: u16, body: String| {
        axum::http::Response::builder()
            .status(status)
            .header("set-cookie", "test-key")
            .body(body)
            .unwrap()
            .into()
    };
    let action = http("GET", API, None);
    let echo = json!({"data":"test-key", "token":"other-key"}).to_string();
    let ok = result(response(200, echo.clone()), &action, &secret()).await;
    assert_eq!(ok.unwrap(), json!({"status":200}));
    for status in [302, 401, 500] {
        let err = result(response(status, echo.clone()), &action, &secret()).await;
        assert!(!format!("{:?}", err.unwrap_err()).contains("test-key"));
    }
    let list = exec("pages.list", None);
    let body = json!({
        "success": true, "result_info":{"total_pages":2},
        "result":[{"name":"docs", "env_vars":{"token":"test-key"}}]
    });
    let ok = result(response(200, body.to_string()), &list, &secret()).await;
    assert_eq!(ok.unwrap(), json!({"projects":["docs"], "has_more":true}));
    for body in [
        body.to_string().replace("docs", "echo-test-key"),
        body.to_string().replace("docs", "bad/name"),
        json!({"success":false, "errors":["test-key"]}).to_string(),
        "test-key".to_string(),
        format!("{body}{}", " ".repeat(MAX_BODY)),
    ] {
        let err = result(response(200, body), &list, &secret()).await;
        assert!(!format!("{:?}", err.unwrap_err()).contains("test-key"));
    }
}
