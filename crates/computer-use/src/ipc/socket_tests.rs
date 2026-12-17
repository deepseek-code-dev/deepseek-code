use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::time::timeout;

struct Peer {
    path: PathBuf,
    listener: UnixListener,
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Peer {
    fn bind() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("cua-{}-{id}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        Self { path, listener }
    }

    fn legacy(&self) -> Value {
        json!({"alive":true,"pid":42,"platform":"mock","socket":self.path})
    }

    fn current(&self) -> Value {
        let mut ping = self.legacy();
        ping["protocol_version"] = json!(1);
        ping["helper_version"] = json!("0.1.0");
        ping["capabilities"] = json!(["future", "element_query"]);
        ping["extra"] = json!(true);
        ping
    }

    fn diagnostics(&self) -> Value {
        json!({"via_helper":true,"helper_pid":42,"helper_socket":self.path,"ready":true,"hints":[]})
    }

    async fn rebind_before_ping_reply(&mut self) {
        let (socket, _) = self.listener.accept().await.unwrap();
        let mut lines = BufReader::new(socket).lines();
        let ping: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(ping["method"], "ping");
        std::fs::remove_file(&self.path).unwrap();
        self.listener = UnixListener::bind(&self.path).unwrap();
        // Only close the old connection after the replacement is listening.
        drop(lines);
    }

    // One connection, then EOF. Record even a forbidden extra request before hanging up.
    async fn serve(&self, replies: Vec<Value>) -> Vec<Value> {
        let (stream, _) = self.listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let mut requests = Vec::new();
        let mut replies = replies.into_iter();
        while let Some(line) = lines.next_line().await.unwrap() {
            requests.push(serde_json::from_str(&line).unwrap());
            let Some(reply) = replies.next() else { break };
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
        requests
    }

    async fn dispatch(
        &self,
        tool: &str,
        args: Value,
        replies: Vec<Value>,
    ) -> (CuaResult<ToolDispatchResult>, Vec<Value>) {
        let (result, requests) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                try_dispatch_via_helper(&self.path, tool, &args),
                self.serve(replies)
            )
        })
        .await
        .expect("client must finish on the original connection");
        assert!(timeout(Duration::from_millis(10), self.listener.accept())
            .await
            .is_err());
        (result.expect("must not fall back locally"), requests)
    }
}

fn ok(value: Value) -> Value {
    json!({"ok":true,"value":value})
}

#[tokio::test]
async fn rejects_unknown_and_malformed_pings_before_input() {
    let peer = Peer::bind();
    for (field, value) in [
        ("protocol_version", json!(99)),
        ("protocol_version", Value::Null),
        ("protocol_version", json!("1")),
        ("capabilities", json!([false])),
        ("helper_version", json!(2)),
        ("pid", json!(0)),
        ("socket", json!("elsewhere")),
        ("alive", json!(false)),
    ] {
        let mut ping = peer.current();
        ping[field] = value;
        let (result, requests) = peer.dispatch("click", json!({}), vec![ok(ping)]).await;
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["method"], "ping");
        assert!(result.is_err(), "accepted invalid {field}");
    }
}

#[tokio::test]
async fn both_legacy_generations_reuse_the_probed_connection_for_ax() {
    let peer = Peer::bind();
    for supported in [true, false] {
        let mut diag = peer.diagnostics();
        let mut state = json!({"rendered_tree":"[0] button OK"});
        if supported {
            diag["supports_element_query"] = json!(true);
            state["matches"] = json!([{"index":0,"enabled":true,"actions":["Press"]}]);
        }
        let (result, requests) = peer
            .dispatch(
                "get_app_state",
                json!({"element_query":"ok","include_ax":true,"disable_diffing":true}),
                vec![ok(peer.legacy()), ok(diag), ok(state.clone())],
            )
            .await;
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0]["method"], "ping");
        assert_eq!(requests[1]["tool"], "diagnostics");
        assert_eq!(requests[2]["tool"], "get_app_state");
        assert_eq!(requests[2]["args"]["disable_diffing"], true);
        assert_eq!(
            requests[2]["args"].get("element_query").is_some(),
            supported
        );
        assert_eq!(result.unwrap().value, state);
    }
}

#[tokio::test]
async fn invalid_legacy_diagnostics_never_authorize_input() {
    let peer = Peer::bind();
    for (field, value) in [
        ("via_helper", json!(false)),
        ("helper_pid", json!(43)),
        ("helper_socket", json!("wrong")),
        ("ready", json!("true")),
        ("supports_element_query", Value::Null),
    ] {
        let mut diag = peer.diagnostics();
        diag[field] = value;
        let (result, requests) = peer
            .dispatch("type_text", json!({}), vec![ok(peer.legacy()), ok(diag)])
            .await;
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["method"], "ping");
        assert_eq!(requests[1]["tool"], "diagnostics");
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn lost_input_ack_is_uncertain_and_never_replayed() {
    let peer = Peer::bind();
    let (result, requests) = peer
        .dispatch("click", json!({}), vec![ok(peer.current())])
        .await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["method"], "ping");
    assert_eq!(requests[1]["tool"], "click");
    assert!(matches!(result, Err(CuaError::UncertainDelivery(_))));
}

#[tokio::test]
async fn current_accepts_extensions_and_preserves_remote_errors() {
    let peer = Peer::bind();
    let err = json!({"ok":false,"error_kind":"stale_element","error":"refresh"});
    let (result, requests) = peer
        .dispatch("click", json!({}), vec![ok(peer.current()), err])
        .await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["tool"], "click");
    assert!(matches!(result, Err(CuaError::StaleElement(msg)) if msg == "refresh"));
}

#[tokio::test]
async fn unresponsive_helper_times_out_before_dispatch() {
    let peer = Peer::bind();
    let result = timeout(
        Duration::from_secs(3),
        try_dispatch_via_helper(&peer.path, "click", &json!({})),
    )
    .await
    .expect("probe must have a deadline")
    .expect("no local fallback");
    assert!(result.unwrap_err().to_string().contains("timeout"));
    let requests = peer.serve(vec![]).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["method"], "ping");
}

#[tokio::test]
async fn missing_optional_capability_keeps_ax_and_reports_limitations() {
    let peer = Peer::bind();
    let mut ping = peer.current();
    ping["capabilities"] = json!(["unknown"]);
    let (result, requests) = peer
        .dispatch(
            "check_permissions",
            json!({}),
            vec![ok(ping.clone()), ok(peer.diagnostics())],
        )
        .await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["tool"], "diagnostics");
    let diag = result.unwrap().value;
    assert_eq!(diag["ready"], true);
    assert!(diag["hints"][0].as_str().unwrap().contains("element_query"));

    let state = json!({"rendered_tree":"[0] button OK"});
    let (result, requests) = peer
        .dispatch(
            "get_app_state",
            json!({"element_query":"ok"}),
            vec![ok(ping), ok(state.clone())],
        )
        .await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["args"], json!({"disable_diffing":true}));
    assert_eq!(result.unwrap().value, state);
}

#[tokio::test]
async fn broken_frames_and_eof_are_distinct_and_stop_the_probe() {
    let peer = Peer::bind();
    for (frame, reason) in [
        (String::new(), "disconnected"),
        ("{broken}\n".into(), "malformed_response"),
        (ok(peer.legacy()).to_string(), "malformed_response"),
        ("x".repeat(64 * 1024), "malformed_response"),
    ] {
        let server = async {
            let (socket, _) = peer.listener.accept().await.unwrap();
            let (read, mut write) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            let req: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(req["method"], "ping");
            write.write_all(frame.as_bytes()).await.unwrap();
            write.shutdown().await.unwrap();
            assert_eq!(lines.next_line().await.unwrap(), None);
        };
        let (probe, ()) = tokio::join!(probe_helper(&peer.path), server);
        assert!(probe.ping.is_none());
        assert_eq!(probe.result.unwrap_err().reason(), reason);
        assert!(timeout(Duration::from_millis(10), peer.listener.accept())
            .await
            .is_err());
    }
}

#[tokio::test]
async fn stalled_diagnostics_keep_ping_but_never_report_local_readiness() {
    let peer = Peer::bind();
    let server = async {
        let (socket, _) = peer.listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        let ping: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(ping["method"], "ping");
        write
            .write_all(format!("{}\n", ok(peer.legacy())).as_bytes())
            .await
            .unwrap();
        let diag: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(diag["tool"], "diagnostics");
        assert_eq!(lines.next_line().await.unwrap(), None);
    };
    let (probe, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(probe_helper(&peer.path), server)
    })
    .await
    .unwrap();
    assert_eq!(probe.ping.unwrap(), peer.legacy());
    assert_eq!(probe.result.unwrap_err().reason(), "timeout");
}

#[tokio::test]
async fn disconnect_or_denial_during_diagnostics_is_not_local_success() {
    let peer = Peer::bind();
    let (result, requests) = peer
        .dispatch("diagnostics", json!({}), vec![ok(peer.current())])
        .await;
    assert!(matches!(result, Err(CuaError::Platform(_))));
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["tool"], "diagnostics");
    let denied = json!({"ok":false,"error_kind":"permission_denied","error":"denied"});
    let (result, requests) = peer
        .dispatch("click", json!({}), vec![ok(peer.legacy()), denied])
        .await;
    assert!(matches!(result, Err(CuaError::PermissionDenied(_))));
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["tool"], "diagnostics");
}

#[tokio::test]
async fn missing_socket_allows_local_mode_but_unknown_protocol_blocks_reset() {
    let peer = Peer::bind();
    let missing = peer.path.with_extension("absent");
    assert!(try_dispatch_via_helper(&missing, "list_apps", &json!({}))
        .await
        .is_none());
    let mut ping = peer.current();
    ping["protocol_version"] = json!(2);
    let (reset, requests) =
        tokio::join!(try_reset_via_helper(&peer.path), peer.serve(vec![ok(ping)]));
    assert!(!reset);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["method"], "ping");
}

#[tokio::test]
async fn status_rebind_during_ping_shares_retry_with_pid_change() {
    for pid_changed in [false, true] {
        let mut peer = Peer::bind();
        let path = peer.path.clone();
        let server = async {
            peer.rebind_before_ping_reply().await;
            let mut diag = peer.diagnostics();
            if pid_changed {
                diag["helper_pid"] = json!(43);
            }
            let requests = peer.serve(vec![ok(peer.current()), ok(diag)]).await;
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0]["method"], "ping");
            assert_eq!(requests[1]["tool"], "diagnostics");
        };
        let (probe, ()) = timeout(Duration::from_secs(1), async {
            tokio::join!(probe_helper(&path), server)
        })
        .await
        .expect("replacement must get exactly one read-only probe");
        assert_eq!(probe.ping.unwrap(), peer.current());
        if pid_changed {
            assert!(matches!(probe.result, Err(ProbeError::PidChanged)));
        } else {
            assert_eq!(
                probe.result.unwrap().diagnostics.unwrap(),
                peer.diagnostics()
            );
        }
        assert!(timeout(Duration::from_millis(10), peer.listener.accept())
            .await
            .is_err());
    }
}

#[tokio::test]
async fn status_rebind_during_ping_twice_stops_after_second_attempt() {
    let mut peer = Peer::bind();
    let path = peer.path.clone();
    let server = async {
        peer.rebind_before_ping_reply().await;
        peer.rebind_before_ping_reply().await;
    };
    let (probe, ()) = timeout(Duration::from_secs(1), async {
        tokio::join!(probe_helper(&path), server)
    })
    .await
    .expect("expected two ping attempts, not one or three");
    assert!(probe.ping.is_none());
    assert!(matches!(probe.result, Err(ProbeError::Disconnected(_))));
    assert!(timeout(Duration::from_millis(10), peer.listener.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn status_detects_rebinding_while_old_connection_can_still_reply() {
    let peer = Peer::bind();
    let server = async {
        let (socket, _) = peer.listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        let req: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(req["method"], "ping");
        std::fs::remove_file(&peer.path).unwrap();
        let next = Peer {
            listener: UnixListener::bind(&peer.path).unwrap(),
            path: peer.path.clone(),
        };
        write
            .write_all(format!("{}\n", ok(peer.legacy())).as_bytes())
            .await
            .unwrap();
        let req: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(req["tool"], "diagnostics");
        write
            .write_all(format!("{}\n", ok(peer.diagnostics())).as_bytes())
            .await
            .unwrap();
        assert_eq!(lines.next_line().await.unwrap(), None);
        let mut ping = next.current();
        let mut diag = next.diagnostics();
        ping["pid"] = json!(43);
        diag["helper_pid"] = json!(43);
        let requests = next.serve(vec![ok(ping), ok(diag)]).await;
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1]["tool"], "diagnostics");
    };
    let (probe, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(probe_helper(&peer.path), server)
    })
    .await
    .unwrap();
    assert_eq!(probe.ping.unwrap()["pid"], 43);
    assert_eq!(probe.result.unwrap().diagnostics.unwrap()["helper_pid"], 43);
}

#[tokio::test]
async fn global_control_needs_a_current_helper_and_is_sent_once() {
    let peer = Peer::bind();
    let click = json!({"action_type":"MouseClick","coordinate":{"x":1,"y":2}});

    let (result, requests) = peer
        .dispatch(crate::GLOBAL_CONTROL, click.clone(), vec![ok(peer.current())])
        .await;
    assert_eq!(requests.len(), 1, "an old helper must not receive the input");
    let error = result.unwrap_err();
    assert!(matches!(error, CuaError::Unsupported(_)), "{error}");
    assert!(error.to_string().contains("dcl cua helper install"));

    let mut ping = peer.current();
    ping["capabilities"] = json!(["element_query", crate::GLOBAL_CONTROL]);
    // A lost reply leaves it unknown whether the click happened.
    let (result, requests) = peer
        .dispatch(crate::GLOBAL_CONTROL, click.clone(), vec![ok(ping.clone())])
        .await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["args"], click);
    assert!(matches!(result, Err(CuaError::UncertainDelivery(_))));

    let capture = json!({"action_type":"Screenshot"});
    let (result, _) = peer
        .dispatch(crate::GLOBAL_CONTROL, capture, vec![ok(ping)])
        .await;
    assert!(!matches!(result, Err(CuaError::UncertainDelivery(_))));
}
