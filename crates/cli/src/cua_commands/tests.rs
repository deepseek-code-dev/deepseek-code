use super::*;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::time::timeout;

#[cfg(target_os = "macos")]
#[test]
fn ensure_is_a_standalone_command_without_install_or_confirmation_flags() {
    use crate::args::Cli;
    use clap::Parser;

    let cmd = ["dcl", "cua", "helper", "ensure"];
    Cli::try_parse_from(cmd).expect("ensure must parse without an install or setup step");
    for flag in ["--signing-identity", "--no-wait", "--yes", "--force"] {
        assert!(Cli::try_parse_from(cmd.into_iter().chain([flag])).is_err());
    }
}

#[test]
fn install_accepts_a_signing_identity_only_on_explicit_install() {
    use crate::args::Cli;
    use clap::Parser;

    let base = ["dcl", "cua", "helper"];
    let identity = ["--signing-identity", "Local Developer"];
    let parse = |action| Cli::try_parse_from(base.into_iter().chain([action]).chain(identity));
    parse("install").expect("explicit installs must accept a fixed signing identity");
    assert!(Cli::try_parse_from(["dcl", "cua", "helper", "install"]).is_ok());
    for action in ["status", "stop", "serve"] {
        assert!(parse(action).is_err());
    }
}

fn legacy(path: &Path) -> Value {
    json!({"alive":true,"pid":12,"platform":"mock","socket":path})
}

fn diagnostics(path: &Path) -> Value {
    json!({"via_helper":true,"helper_pid":12,"helper_socket":path,"ready":true,
           "accessibility_trusted":true,"screen_recording_granted":true,"screen_locked":false,
           "supports_element_query":true,"hints":[]})
}

// Each entry is a different connection. Only the two read-only requests are legal.
async fn status(path: &Path, attempts: Vec<(Value, Option<Value>)>) -> Value {
    let listener = UnixListener::bind(path).unwrap();
    let server = async {
        for (ping, diag) in attempts {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            for (method, value) in [("ping", Some(ping)), ("dispatch", diag)] {
                let Some(value) = value else { break };
                let req: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(req["method"], method);
                if method == "dispatch" {
                    assert_eq!(req["tool"], "diagnostics");
                }
                let reply = json!({"ok":true,"value":value});
                write
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
            assert_eq!(lines.next_line().await.unwrap(), None);
        }
    };
    let (report, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(helper_status(path), server)
    })
    .await
    .unwrap();
    assert!(timeout(Duration::from_millis(10), listener.accept())
        .await
        .is_err());
    report
}

#[tokio::test]
async fn status_reuses_both_legacy_generations_without_requiring_an_upgrade() {
    for supported in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cua.sock");
        let mut diag = diagnostics(&path);
        if !supported {
            diag.as_object_mut()
                .unwrap()
                .remove("supports_element_query");
        }
        let report = status(&path, vec![(legacy(&path), Some(diag.clone()))]).await;
        assert_eq!(report["running"], true);
        assert_eq!(report["socket"], json!(path));
        assert_eq!(report["ping"], legacy(&path));
        assert_eq!(report["compatibility"], "legacy");
        assert_eq!(report["diagnostics"]["ready"], true);
        assert!(report.get("hint").is_none());
        if supported {
            assert_eq!(report["capabilities"], json!(["element_query"]));
            assert_eq!(report["diagnostics"], diag);
        } else {
            assert_eq!(report["capabilities"], json!([]));
            assert!(report["diagnostics"]["hints"][0]
                .as_str()
                .unwrap()
                .contains("getAXStateAndScreenshot"));
        }
    }
}

#[tokio::test]
async fn status_reprobes_changed_pid_once_and_never_mixes_reports() {
    for changed_again in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cua.sock");
        let mut diag = diagnostics(&path);
        diag["helper_pid"] = json!(13);
        let mut next = legacy(&path);
        next["pid"] = json!(13);
        next["protocol_version"] = json!(1);
        next["helper_version"] = json!("9.9.9");
        next["capabilities"] = json!(["element_query", "new_feature"]);
        let mut second = diag.clone();
        second["ready"] = json!(false);
        second["screen_locked"] = json!(true);
        if changed_again {
            second["helper_pid"] = json!(14);
        }
        let report = status(
            &path,
            vec![
                (legacy(&path), Some(diag)),
                (next.clone(), Some(second.clone())),
            ],
        )
        .await;
        assert_eq!(report["ping"], next);
        if changed_again {
            assert_eq!(report["reason"], "pid_changed");
            assert!(report["diagnostics"].is_null());
        } else {
            assert_eq!(report["compatibility"], "current");
            assert_eq!(report["diagnostics"], second);
            assert_eq!(report["capabilities"], json!(["element_query"]));
        }
    }
}

#[tokio::test]
async fn status_rejects_another_socket_or_local_diagnostics() {
    for field in ["helper_socket", "via_helper"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cua.sock");
        let mut diag = diagnostics(&path);
        diag[field] = if field == "via_helper" {
            json!(false)
        } else {
            json!("wrong")
        };
        let report = status(&path, vec![(legacy(&path), Some(diag))]).await;
        assert_eq!(report["running"], true);
        assert_eq!(report["reason"], "identity_mismatch");
        assert!(report["diagnostics"].is_null());
    }
}

#[tokio::test]
async fn status_distinguishes_absent_refused_and_incompatible() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cua.sock");
    let missing = helper_status(&path).await;
    assert_eq!(missing["running"], false);
    assert_eq!(missing["reason"], "not_found");
    assert!(missing["hint"].is_string());
    let mut ping = legacy(&path);
    ping["protocol_version"] = json!(42);
    let report = status(&path, vec![(ping.clone(), None)]).await;
    assert_eq!(report["running"], true);
    assert_eq!(report["ping"], ping);
    assert_eq!(report["compatibility"], "incompatible");
    assert_eq!(report["reason"], "unsupported_protocol");
    assert!(report["diagnostics"].is_null());
    let refused = helper_status(&path).await;
    assert_eq!(refused["running"], false);
    assert_eq!(refused["reason"], "connection_refused");
}
