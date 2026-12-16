//! Only this test binary has a simulated launchd. There is no CLI test switch.
use super::*;
use std::io::Write;
use tokio::time::{sleep, timeout, Duration};

struct Rig {
    paths: Paths,
    root: PathBuf,
    fault: Cell<&'static str>,
    server: RefCell<Option<JoinHandle<()>>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
    }
}

impl Rig {
    fn open(root: &Path) -> Self {
        Self {
            paths: Paths::new(root, root.join("s"), 501),
            root: root.to_owned(),
            fault: Cell::new(""),
            server: RefCell::default(),
        }
    }

    fn installed(root: &Path) -> Self {
        let r = Self::open(root);
        let contents = r.paths.app.join("Contents");
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        fs::create_dir_all(r.paths.plist.parent().unwrap()).unwrap();
        fs::write(r.exe(), "fixture").unwrap();
        plist::to_file_xml(contents.join("Info.plist"), &json!({
            "CFBundleIdentifier": LABEL, "CFBundleExecutable":"dcl-cua-helper", "CFBundlePackageType":"APPL"
        })).unwrap();
        plist::to_file_xml(&r.paths.plist, &json!({
            "Label":LABEL,"ProgramArguments":[r.exe(),"cua","helper","serve","--socket",r.paths.socket],
            "LimitLoadToSessionType":"Aqua","RunAtLoad":true,"KeepAlive":true,
            "StandardOutPath":root.join("cua-helper.log"),"StandardErrorPath":root.join("cua-helper.log")
        })).unwrap();
        r
    }

    fn exe(&self) -> PathBuf {
        self.paths.app.join("Contents/MacOS/dcl-cua-helper")
    }

    fn pid(&self) -> Option<u32> {
        fs::read_to_string(self.root.join("pid"))
            .ok()
            .map(|s| s.parse().unwrap())
    }

    fn calls(&self, file: &str) -> Vec<String> {
        fs::read_to_string(self.root.join(file))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn start(&self, pid: u32, mode: &'static str) {
        if let Some(server) = self.server.take() {
            server.abort();
            fs::remove_file(&self.paths.socket).unwrap();
        }
        let socket = self.paths.socket.clone();
        let listener = UnixListener::bind(&socket).unwrap();
        let root = self.root.clone();
        fs::write(root.join("pid"), pid.to_string()).unwrap();
        self.server.replace(Some(tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                record(&root, "connections", "accepted");
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let claimed = if mode == "wrong pid" { 999 } else { pid };
                    let mut frame = json!({"ok":true});
                    match (req["method"].as_str(), req["tool"].as_str()) {
                        (Some("ping"), _) => {
                            if mode == "hung" { pending::<()>().await; }
                            let mut ping = json!({"alive":true,"pid":claimed,"platform":"macos","socket":socket});
                            if mode != "legacy" {
                                ping["protocol_version"] = json!(if mode == "incompatible" { 99 } else { 1 });
                                ping["helper_version"] = json!("old");
                                ping["capabilities"] = json!([]);
                            }
                            frame["value"] = ping;
                        }
                        (Some("dispatch"), Some("diagnostics")) => {
                            let ax = !matches!(mode, "ax" | "both") || root.join("granted").exists();
                            let sr = !matches!(mode, "sr" | "both");
                            let locked = mode == "locked";
                            frame["value"] = json!({"via_helper":mode != "local", "helper_socket":socket,
                                "helper_pid":claimed,"platform":"macos","ready":ax && sr && !locked,
                                "accessibility_trusted":ax,"screen_recording_granted":sr,"screen_locked":locked});
                            if mode == "missing field" { frame["value"]["screen_locked"] = Value::Null; }
                            if mode == "diagnostic error" { frame = json!({"ok":false,"error":"diagnostic failed"}); }
                        }
                        (Some("dispatch"), Some("request_permission")) => {
                            record(&root, "requests", req["args"]["kind"].as_str().unwrap());
                            frame["value"] = json!({"opened":true});
                        }
                        _ => {record(&root,"forbidden", &line); return;}
                    }
                    if write.write_all(format!("{frame}\n").as_bytes()).await.is_err() {break;}
                }
            }
        })));
    }

    async fn check(&self, state: &str, actions: &[&str]) -> Value {
        let report = self.paths.ensure(self, pending()).await;
        let value: Value = serde_json::from_slice(&serde_json::to_vec(&report).unwrap()).unwrap();
        assert_eq!(value["state"], state, "{value}");
        assert_eq!(value["actions"], json!(actions), "{value}");
        assert_eq!(report.exit_code(), i32::from(state != "ready"));
        assert!(value["next_step"].is_string() && value["running"].is_boolean());
        assert_eq!(value["socket"], json!(self.paths.socket));
        assert!(self.calls("forbidden").is_empty());
        value
    }
}

fn record(root: &Path, file: &str, item: &str) {
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(root.join(file))
        .unwrap()
        .write_all(format!("{item}\n").as_bytes())
        .unwrap();
}

// Invoke two copies of the test binary (not dcl) against the same simulated job.
#[tokio::test]
async fn independent_processes_share_one_recovery_and_reprobe_after_lock() {
    if let Some(root) = std::env::var_os("CUA_FIXTURE_CHILD") {
        let r = Rig::open(Path::new(&root));
        r.fault.set("shared");
        let out = r.paths.ensure(&r, pending()).await;
        assert_eq!(
            out.exit_code(),
            0,
            "{}",
            serde_json::to_string(&out).unwrap()
        );
        record(&r.root, "results", &serde_json::to_string(&out).unwrap());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let r = Rig::installed(dir.path());
    let guard = fs::File::create(r.paths.journal.with_extension("lock")).unwrap();
    guard.try_lock().unwrap();
    let spawn = || {
        tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ensure::independent_processes_share_one_recovery_and_reprobe_after_lock",
            ])
            .env("CUA_FIXTURE_CHILD", dir.path())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let (mut a, mut b) = (spawn(), spawn());
    timeout(Duration::from_secs(8), async {
        while r
            .calls("events")
            .iter()
            .filter(|e| *e == "--verify")
            .count()
            < 2
        {
            sleep(Duration::from_millis(20)).await;
        }
        assert!(r.calls("actions").is_empty());
        drop(guard);
        while r.calls("actions").is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
        r.start(std::process::id(), "ready");
        assert!(a.wait().await.unwrap().success());
        assert!(b.wait().await.unwrap().success());
    })
    .await
    .unwrap();
    assert_eq!(r.calls("actions"), ["bootstrap"]);
    let reports: Vec<Value> = r
        .calls("results")
        .iter()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(reports.len(), 2);
    assert_eq!(
        reports.iter().filter(|v| v["actions"] == json!([])).count(),
        1
    );
    assert!(reports
        .iter()
        .all(|v| v["ping"]["pid"] == std::process::id()));
}

impl System for Rig {
    async fn probe_with_peer(&self, socket: &Path) -> (ipc::HelperProbe, Option<u32>) {
        let (probe, peer) = ipc::probe_helper_with_peer_pid(socket).await;
        // Only the simulated replacement uses a virtual PID in this process.
        if peer == Some(std::process::id()) && self.pid() == Some(42) {
            return (probe, Some(42));
        }
        (probe, peer)
    }

    fn alive(&self, pid: u32) -> Result<bool> {
        Ok(self.pid() == Some(pid))
    }

    async fn run(&self, tool: &str, args: &[&str]) -> Result<Output> {
        let fault = self.fault.get();
        let label = format!("gui/501/{LABEL}");
        if tool == "/usr/bin/codesign" {
            assert_eq!(Path::new(args.last().unwrap()), self.paths.app);
            assert!(args[0] == "-d" || args[..2] == ["--verify", "--strict"]);
            record(&self.root, "events", args[0]);
            if fault == "command timeout" {
                pending::<()>().await;
            }
            return reply(
                i32::from(fault == "invalid signature"),
                format!("Identifier={LABEL}\nSignature=adhoc"),
            );
        }
        assert_eq!(tool, "/bin/launchctl");
        record(&self.root, "events", args[0]);
        if args[0] == "print" {
            if fault == "no gui" {
                return reply(125, "Could not find domain");
            }
            if args[1] == "gui/501" {
                return reply(0, "gui/501 = {");
            }
            assert_eq!(args[1], label);
            let Some(pid) = self.pid() else {
                return reply(113, "Could not find service");
            };
            let pid_line = if pid == 0 {
                String::new()
            } else {
                format!("pid = {pid}")
            };
            let program = if fault == "foreign" {
                PathBuf::from("/different")
            } else {
                self.exe()
            };
            return reply(0,format!("{label} = {{\npath = {}\nprogram = {}\narguments = {{\n{}\ncua\nhelper\nserve\n--socket\n{}\n}}\n{pid_line}\n}}",self.paths.plist.display(),program.display(),self.exe().display(),self.paths.socket.display()));
        }
        let action = match args {
            ["bootstrap", "gui/501", file] if Path::new(file) == self.paths.plist => "bootstrap",
            ["kickstart", job] if *job == label => "kickstart",
            ["kickstart", "-k", job] if *job == label => "kickstart -k",
            _ => panic!("forbidden action {args:?}"),
        };
        record(&self.root, "actions", action);
        if fault == "late listener" {
            self.server.borrow().as_ref().unwrap().abort();
            fs::write(self.root.join("pid"), "42")?;
            return reply(0, "");
        }
        if fault == "shared" || fault == "same pid" {
            return reply(0, "");
        }
        if fault == "error5 absent" {
            return reply(5, "");
        }
        if fault == "cancel" {
            pending::<()>().await;
        }
        self.start(
            if fault == "spoof restart" {
                std::process::id() + 1
            } else {
                42
            },
            if fault == "still missing" {
                "sr"
            } else {
                "ready"
            },
        );
        reply(if fault == "error5" { 5 } else { 0 }, "")
    }
}

#[tokio::test]
async fn healthy_repeat_legacy_permissions_and_screen_lock_are_read_only() {
    for (mode, state) in [
        ("ready", "ready"),
        ("legacy", "ready"),
        ("ax", "needs_permission"),
        ("sr", "needs_permission"),
        ("locked", "screen_locked"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let r = Rig::installed(dir.path());
        r.start(std::process::id(), mode);
        for _ in 0..2 {
            let out = r.check(state, &[]).await;
            assert_eq!(out["diagnostics"]["helper_pid"], std::process::id());
            assert_eq!(
                out["compatibility"],
                if mode == "legacy" {
                    "legacy"
                } else {
                    "current"
                }
            );
            if state == "needs_permission" {
                assert_eq!(
                    out["missing_permissions"],
                    json!([if mode == "ax" {
                        "accessibility"
                    } else {
                        "screen_recording"
                    }])
                );
                assert!(out["next_step"].as_str().unwrap().contains("dcl cua setup"));
            }
        }
        assert_eq!(r.calls("connections").len(), 2);
        assert!(!r.paths.journal.with_extension("lock").exists());
        assert!(r.calls("actions").is_empty() && r.calls("requests").is_empty());
    }
}

#[tokio::test]
async fn refusal_and_diagnostic_failures_never_start_or_kill() {
    for (mode, fault, state) in [
        ("ready", "invalid signature", "repair_required"),
        ("ready", "no gui", "no_gui"),
        ("ready", "foreign", "unmanaged"),
        ("wrong pid", "", "unmanaged"),
        ("local", "", "unmanaged"),
        ("diagnostic error", "", "diagnostics_failed"),
        ("missing field", "", "diagnostics_failed"),
        ("incompatible", "", "incompatible"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let r = Rig::installed(dir.path());
        r.start(std::process::id(), mode);
        r.fault.set(fault);
        r.check(state, &[]).await;
        assert!(r.calls("actions").is_empty() && r.calls("requests").is_empty());
    }
}

#[tokio::test]
async fn absent_partial_wrong_plist_or_pending_install_never_triggers_recovery() {
    let dir = tempfile::tempdir().unwrap();
    Rig::open(dir.path()).check("not_installed", &[]).await;
    let r = Rig::installed(dir.path());
    fs::write(&r.paths.journal, "do not recover").unwrap();
    r.check("repair_required", &[]).await;
    assert_eq!(fs::read(&r.paths.journal).unwrap(), b"do not recover");
    fs::remove_file(&r.paths.journal).unwrap();
    let mut plist: Value = plist::from_file(&r.paths.plist).unwrap();
    plist["ProgramArguments"][5] = json!("/different");
    plist::to_file_xml(&r.paths.plist, &plist).unwrap();
    r.check("repair_required", &[]).await;
    fs::remove_file(&r.paths.plist).unwrap();
    r.check("repair_required", &[]).await;
    assert!(r.calls("actions").is_empty());
    assert!(!r.paths.journal.with_extension("lock").exists());
}

#[tokio::test]
async fn starts_once_after_rechecking_and_verifies_error_five() {
    for (fault, action, state) in [
        ("", "bootstrap", "ready"),
        ("idle", "kickstart", "ready"),
        ("error5", "bootstrap", "ready"),
        ("error5 absent", "bootstrap", "start_failed"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let r = Rig::installed(dir.path());
        r.fault.set(fault);
        if fault == "idle" {
            fs::write(dir.path().join("pid"), "0").unwrap();
        }
        r.check(state, &[action]).await;
        let events = r.calls("events");
        let at = events.iter().position(|e| e == action).unwrap();
        assert!(events[..at].iter().filter(|e| *e == "--verify").count() >= 2);
        assert!(events[at + 1..].iter().any(|e| e == "print"));
        if state == "ready" {
            r.check("ready", &[]).await;
        }
        assert_eq!(r.calls("actions"), [action]);
    }
}

#[tokio::test]
async fn delayed_socket_wins_grace_period_and_stuck_pid_requires_a_new_process() {
    let dir = tempfile::tempdir().unwrap();
    let r = Rig::installed(dir.path());
    fs::write(dir.path().join("pid"), std::process::id().to_string()).unwrap();
    tokio::join!(r.check("ready", &[]), async {
        sleep(Duration::from_millis(200)).await;
        r.start(std::process::id(), "ready");
    });
    assert!(r.calls("actions").is_empty());
    for (fault, state) in [("", "ready"), ("same pid", "restart_failed")] {
        let dir = tempfile::tempdir().unwrap();
        let r = Rig::installed(dir.path());
        r.fault.set(fault);
        fs::write(dir.path().join("pid"), "41").unwrap();
        let out = r.check(state, &["kickstart -k"]).await;
        assert_eq!(r.calls("actions"), ["kickstart -k"]);
        assert!(out["next_step"].as_str().unwrap().contains("AX"));
        if state == "ready" {
            assert_eq!(out["ping"]["pid"], 42);
        }
    }
}

#[tokio::test]
async fn hung_listener_requires_matching_peer_pid_before_one_restart() {
    let dir = tempfile::tempdir().unwrap();
    let r = Rig::installed(dir.path());
    r.start(std::process::id() + 1, "hung");
    r.check("unmanaged", &[]).await;
    assert!(r.calls("actions").is_empty());
    r.start(std::process::id(), "hung");
    r.check("ready", &["kickstart -k"]).await;
    assert_eq!(r.calls("actions"), ["kickstart -k"]);
}

#[tokio::test]
async fn restart_waits_for_replacement_listener_without_removing_old_socket() {
    let dir = tempfile::tempdir().unwrap();
    let r = Rig::installed(dir.path());
    r.start(std::process::id(), "ax");
    r.fault.set("late listener");
    let (report, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(
            r.paths
                .run_setup(&r, false, true, async { true }, pending()),
            async {
                while r.calls("actions").is_empty() {
                    sleep(Duration::from_millis(20)).await;
                }
                sleep(Duration::from_millis(450)).await;
                assert!(r.paths.socket.exists());
                r.start(42, "ready");
            }
        )
    })
    .await
    .unwrap();
    assert_eq!(report.state, "ready");
    assert_eq!(r.calls("actions"), ["kickstart -k"]);
}

#[tokio::test]
async fn managed_peer_ensure_rejects_consistent_spoofed_readiness() {
    for mode in ["ready", "legacy"] {
        let dir = tempfile::tempdir().unwrap();
        let r = Rig::installed(dir.path());
        let claimed = std::process::id() + 1;
        r.start(claimed, mode);
        let status = status::helper_status(&r.paths.socket).await;
        assert_eq!(status["ping"]["pid"], claimed);
        assert_eq!(status["diagnostics"]["helper_pid"], claimed);
        assert_eq!(status["diagnostics"]["ready"], true);
        assert_eq!(r.pid(), Some(claimed));
        let out = r.check("unmanaged", &[]).await;
        assert_eq!(out["reason"], "identity_mismatch");
        assert!(out["diagnostics"].is_null());
        assert_eq!(r.calls("connections").len(), 2);
        assert!(r.calls("actions").is_empty() && r.calls("requests").is_empty());
        assert!(!r.paths.journal.with_extension("lock").exists());
    }
}

#[tokio::test]
async fn managed_peer_setup_rejects_spoof_before_request_or_confirmation() {
    for mode in ["ready", "ax"] {
        let dir = tempfile::tempdir().unwrap();
        let r = Rig::installed(dir.path());
        r.start(std::process::id() + 1, mode);
        let report = r
            .paths
            .run_setup(
                &r,
                false,
                true,
                async { panic!("unexpected prompt") },
                pending(),
            )
            .await;
        assert_eq!(report.state, "unmanaged");
        assert_eq!(report.exit_code(), 1);
        assert!(report.actions.is_empty());
        assert_eq!(r.calls("connections").len(), 1);
        assert!(r.calls("actions").is_empty() && r.calls("requests").is_empty());
        assert!(r.calls("forbidden").is_empty());
    }
}

#[tokio::test]
async fn managed_peer_rebind_before_confirmation_never_restarts() {
    if let Some(root) = std::env::var_os("CUA_REBIND_FIXTURE") {
        let r = Rig::open(Path::new(&root));
        let claimed = r.pid().unwrap();
        assert_ne!(claimed, std::process::id());
        r.start(claimed, "ax");
        fs::write(r.root.join("bound"), "").unwrap();
        timeout(Duration::from_secs(8), async {
            while !r.root.join("done").exists() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let r = Rig::installed(dir.path());
    r.start(std::process::id(), "ax");
    let mut child = None;
    let confirm = async {
        assert_eq!(r.calls("requests"), ["accessibility"]);
        r.server.borrow().as_ref().unwrap().abort();
        fs::remove_file(&r.paths.socket).unwrap();
        child = Some(
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "ensure::managed_peer_rebind_before_confirmation_never_restarts",
                ])
                .env("CUA_REBIND_FIXTURE", dir.path())
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
        );
        while !dir.path().join("bound").exists() {
            sleep(Duration::from_millis(20)).await;
        }
        true
    };
    let report = timeout(
        Duration::from_secs(6),
        r.paths.run_setup(&r, false, true, confirm, pending()),
    )
    .await
    .unwrap();
    fs::write(dir.path().join("done"), "").unwrap();
    assert!(child.unwrap().wait().await.unwrap().success());
    assert!(r.calls("actions").is_empty(), "{:?}", r.calls("actions"));
    assert_eq!(report.state, "unmanaged");
    assert_eq!(report.exit_code(), 1);
    assert_eq!(r.calls("requests"), ["accessibility"]);
    assert!(r.calls("forbidden").is_empty());
}

#[tokio::test]
async fn managed_peer_rejects_spoofed_replacement_after_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let r = Rig::installed(dir.path());
    r.start(std::process::id(), "ax");
    r.fault.set("spoof restart");
    let report = r
        .paths
        .run_setup(&r, false, true, async { true }, pending())
        .await;
    assert_eq!(report.state, "unmanaged");
    assert_eq!(report.exit_code(), 1);
    assert_eq!(r.calls("requests"), ["accessibility"]);
    assert_eq!(r.calls("actions"), ["kickstart -k"]);
    assert!(r.calls("forbidden").is_empty());
}

#[tokio::test]
async fn permissions_reject_spoofed_pid_even_with_consistent_frames() {
    let dir = tempfile::tempdir().unwrap();
    let r = Rig::installed(dir.path());
    let claimed = std::process::id() + 1;
    r.start(claimed, "ax");
    let result = deepseek_code_core::computer_use::ipc::request_helper_permission(
        &r.paths.socket,
        claimed,
        "accessibility",
    )
    .await;
    assert!(result.is_err());
    assert!(r.calls("requests").is_empty());
}

#[tokio::test]
async fn unmanaged_diagnostics_cannot_claim_managed_readiness() {
    let dir = tempfile::tempdir().unwrap();
    let r = Rig::installed(dir.path());
    r.start(41, "ready");
    let report = macos::Report::unmanaged(&r.paths.socket, true, "custom".into()).await;
    assert_eq!(report.exit_code(), 1);
    assert_eq!(report.state, "unmanaged");
    assert!(r.calls("events").is_empty() && r.calls("actions").is_empty());
}

#[tokio::test]
async fn changed_helper_cannot_receive_a_permission_request_or_restart() {
    let dir = tempfile::tempdir().unwrap();
    let r = Rig::installed(dir.path());
    r.start(std::process::id(), "ax");
    assert!(
        ipc::request_helper_permission(&r.paths.socket, 40, "accessibility")
            .await
            .is_err()
    );
    ipc::request_helper_permission(&r.paths.socket, std::process::id(), "screen_recording")
        .await
        .unwrap();
    assert!(r.calls("requests").is_empty());
    let report = r
        .paths
        .run_setup(
            &r,
            false,
            true,
            async {
                r.start(42, "ax");
                true
            },
            pending(),
        )
        .await;
    assert_eq!(report.state, "needs_permission");
    assert_eq!(r.calls("requests"), ["accessibility"]);
    assert!(r.calls("actions").is_empty());
}

#[tokio::test]
async fn timeout_and_cancel_preserve_started_actions_without_retrying() {
    let dir = tempfile::tempdir().unwrap();
    let r = Rig::installed(dir.path());
    r.fault.set("command timeout");
    tokio::time::pause();
    timeout(Duration::from_secs(16), r.check("timeout", &[]))
        .await
        .unwrap();
    r.fault.set("");
    let guard = fs::File::create(r.paths.journal.with_extension("lock")).unwrap();
    guard.try_lock().unwrap();
    timeout(Duration::from_secs(16), r.check("timeout", &[]))
        .await
        .unwrap();
    drop(guard);
    tokio::time::resume();
    assert!(r.calls("actions").is_empty());
    r.fault.set("cancel");
    let report = r
        .paths
        .ensure(&r, async {
            while r.calls("actions").is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await;
    assert_eq!(report.state, "cancelled");
    assert_eq!(report.actions, ["bootstrap"]);
    assert_eq!(r.calls("actions"), ["bootstrap"]);
}

#[tokio::test]
async fn setup_only_requests_missing_items_and_requires_explicit_interactive_confirmation() {
    for (mode, no_wait, tty, yes, requests, restarts) in [
        ("ready", false, true, true, vec![], 0),
        ("locked", false, true, true, vec![], 0),
        ("ax", true, true, true, vec!["accessibility"], 0),
        ("sr", false, false, true, vec!["screen_recording"], 0),
        (
            "both",
            false,
            true,
            false,
            vec!["accessibility", "screen_recording"],
            0,
        ),
        ("sr", false, true, true, vec!["screen_recording"], 1),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let r = Rig::installed(dir.path());
        r.start(std::process::id(), mode);
        let prompts = Cell::new(0);
        let report = r
            .paths
            .run_setup(
                &r,
                no_wait,
                tty,
                async {
                    prompts.set(prompts.get() + 1);
                    yes
                },
                pending(),
            )
            .await;
        assert_eq!(r.calls("requests"), requests);
        assert_eq!(r.calls("actions"), vec!["kickstart -k"; restarts]);
        assert_eq!(
            prompts.get(),
            usize::from(!no_wait && tty && !requests.is_empty())
        );
        if !requests.is_empty() {
            assert_eq!(
                report.state,
                if restarts == 1 {
                    "ready"
                } else {
                    "needs_permission"
                }
            );
        }
    }
}

#[tokio::test]
async fn setup_rechecks_before_restart_and_does_not_repeat_if_still_denied() {
    for granted in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let r = Rig::installed(dir.path());
        r.fault.set("still missing");
        r.start(std::process::id(), "ax");
        let report = r
            .paths
            .run_setup(
                &r,
                false,
                true,
                async {
                    if granted {
                        fs::write(dir.path().join("granted"), "").unwrap();
                    }
                    true
                },
                pending(),
            )
            .await;
        assert_eq!(
            report.state,
            if granted { "ready" } else { "needs_permission" }
        );
        assert_eq!(r.calls("actions").len(), usize::from(!granted));
        assert_eq!(r.calls("requests"), ["accessibility"]);
    }
}
