//! Exercise the installer, filesystem and real Unix IPC without linking its native command adapter.
#![cfg(target_os = "macos")]

#[path = "cua_helper_install/ensure.rs"]
mod ensure;
#[path = "../src/cua_commands/macos/mod.rs"]
mod macos;
#[path = "../src/cua_commands/status.rs"]
mod status;

use anyhow::{bail, Result};
use deepseek_code_core::computer_use::ipc;
use macos::{Output, Paths, System};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::fs;
use std::future::pending;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

const KEY: &str = "1234567890ABCDEF1234567890ABCDEF12345678";
const OTHER: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const LABEL: &str = "ai.deepseek.code.computer-use";
const DR: &str = r#"identifier "ai.deepseek.code.computer-use" and anchor trusted"#;

#[derive(Default)]
struct Mock {
    calls: RefCell<Vec<String>>,
    loaded: Cell<bool>,
    pid: Cell<u32>,
    next_pid: Cell<u32>,
    server: RefCell<Option<JoinHandle<()>>>,
    fault: Cell<&'static str>,
    fail_restore: Cell<bool>,
    old_alive: Cell<bool>,
    exits_at: Cell<Option<tokio::time::Instant>>,
    denied_pid: Cell<u32>,
    denials_left: Cell<u32>,
    restore_idle: Cell<bool>,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

impl Mock {
    fn count(&self, action: &str) -> usize {
        self.calls.borrow().iter().filter(|s| *s == action).count()
    }

    fn record(&self, action: &str) {
        self.calls.borrow_mut().push(action.into());
    }

    fn unload(&self) {
        self.loaded.set(false);
        self.pid.set(0);
        if let Some(server) = self.server.take() {
            server.abort();
        }
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.unload();
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    paths: Paths,
    exe: PathBuf,
    sys: Mock,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("a & b <fixture> ' \"");
        let paths = Paths::new(&home, dir.path().join("s & x"), 501);
        let exe = dir.path().join("fixture");
        fs::write(&exe, b"A").unwrap();
        Self {
            dir,
            paths,
            exe,
            sys: Mock::default(),
        }
    }

    async fn install(&self, identity: Option<&str>) -> Result<u32> {
        self.paths
            .install(self, &self.exe, identity, pending())
            .await
    }

    async fn baseline(&self, identity: Option<&str>) {
        self.install(identity).await.unwrap();
        self.sys.calls.borrow_mut().clear();
        fs::write(&self.exe, b"B").unwrap();
    }

    fn binary(&self) -> PathBuf {
        self.paths.app.join("Contents/MacOS/dcl-cua-helper")
    }

    fn agent(&self) -> Value {
        plist::from_file(&self.paths.plist).unwrap()
    }

    fn start(&self, fault: &'static str) {
        self.sys.loaded.set(true);
        if fault == "idle" {
            return;
        }
        let pid = self.sys.next_pid.get() + 1;
        self.sys.next_pid.set(pid);
        self.sys.pid.set(pid);
        let socket = self.paths.socket.clone();
        let listener = UnixListener::bind(&socket).unwrap();
        self.sys.server.replace(Some(tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let value = match req["method"].as_str().unwrap() {
                        "ping" => json!({"alive":true,"socket":socket,"platform":"macos",
                            "pid":if fault == "wrong pid" {99} else {pid},
                            "protocol_version":if fault == "bad protocol" {42} else {1},
                            "helper_version":"3.1.0","capabilities":["element_query"]}),
                        "dispatch" => {
                            assert_eq!(req["tool"], "diagnostics");
                            json!({"via_helper":fault != "local", "helper_socket":socket,
                                "helper_pid":if fault == "wrong pid" {99} else {pid},
                                "ready":false,"screen_locked":true,"accessibility_trusted":false,
                                "screen_recording_granted":false,"hints":[]})
                        }
                        other => panic!("unexpected IPC {other}"),
                    };
                    let frame = json!({"ok":true,"value":value});
                    write
                        .write_all(format!("{frame}\n").as_bytes())
                        .await
                        .unwrap();
                }
            }
        })));
    }
}

fn reply(code: i32, text: impl Into<String>) -> Result<Output> {
    Ok(Output {
        code,
        text: text.into(),
    })
}

impl System for Fixture {
    async fn probe_with_peer(&self, socket: &Path) -> (ipc::HelperProbe, Option<u32>) {
        let (probe, peer) = ipc::probe_helper_with_peer_pid(socket).await;
        let pid = self.sys.pid.get();
        if pid != 0 && pid == self.sys.denied_pid.get() && probe.result.is_ok() {
            self.sys.record("startup IPC");
        }
        let spoof = matches!(
            (self.sys.fault.get(), pid),
            ("spoof old", 1) | ("spoof activation", 2)
        );
        // Only the in-process mock job stands in for launchd's numbered generations.
        if peer == Some(std::process::id()) && !spoof {
            return (probe, Some(pid));
        }
        (probe, peer)
    }

    fn alive(&self, pid: u32) -> Result<bool> {
        if let Some(exit) = self.sys.exits_at.get() {
            assert_eq!(pid, 1);
            assert_eq!(fs::read(self.binary())?, b"A");
            assert!(self.paths.socket.exists());
            if tokio::time::Instant::now() < exit {
                return Ok(true);
            }
            self.sys.exits_at.set(None);
            tokio::time::resume();
        }
        if pid == self.sys.denied_pid.get() && self.sys.pid.get() == pid {
            let left = self.sys.denials_left.get();
            if left > 0 {
                self.sys.denials_left.set(left - 1);
                self.sys.record("EPERM");
                return Err(std::io::Error::from_raw_os_error(libc::EPERM).into());
            }
            self.sys.record("startup PID");
        }
        Ok(self.sys.pid.get() == pid || self.sys.old_alive.get())
    }

    async fn run(&self, tool: &str, args: &[&str]) -> Result<Output> {
        let sys = &self.sys;
        let fault = sys.fault.get();
        let last = Path::new(args.last().unwrap());
        match tool {
            "/usr/bin/security" => {
                assert_eq!(args, ["find-identity", "-v", "-p", "codesigning"]);
                sys.record("lookup");
                if fault == "lookup failed" {
                    return reply(1, "keychain unavailable");
                }
                let mut listing = format!("  1) {KEY} \"Local Developer\"\n");
                if fault == "ambiguous" {
                    listing += &format!("  2) {OTHER} \"Local Developer\"\n");
                }
                if fault == "changed key" {
                    listing += &format!("  2) {OTHER} \"Different Developer\"\n");
                }
                reply(0, listing)
            }
            "/usr/bin/plutil" => {
                assert_eq!(args[0], "-lint");
                let _: Value = plist::from_file(last)?;
                sys.record("lint");
                reply(i32::from(fault == "lint"), "")
            }
            "/usr/bin/codesign" => {
                assert!(!args.contains(&"--deep"));
                let cert = last.join("Contents/fixture-signer");
                if let Some(i) = args.iter().position(|s| *s == "--sign") {
                    sys.record("sign");
                    assert_ne!(last, self.paths.app);
                    if fault == "pause" {
                        sys.entered.notify_one();
                        sys.resume.notified().await;
                    }
                    assert!(last.join("Contents/MacOS/dcl-cua-helper").is_file());
                    if fault == "locked" {
                        return reply(1, "errSecInternalComponent");
                    }
                    if fault == "changed during signing" {
                        sys.fault.set("foreign");
                    }
                    fs::write(
                        cert,
                        if fault == "wrong signer" {
                            OTHER
                        } else {
                            args[i + 1]
                        },
                    )?;
                    return reply(0, "");
                }
                let signer = fs::read_to_string(cert)?;
                let old = last == self.paths.app;
                if args.contains(&"--verify") {
                    assert!(args.contains(&"--strict"));
                    if let Some(i) = args.iter().position(|s| *s == "-R") {
                        let req = args[i + 1];
                        if req == format!("={DR}") {
                            sys.record("old DR");
                            return reply(i32::from(fault == "DR"), "");
                        }
                        sys.record("leaf");
                        assert!(req.contains("certificate leaf = H\""));
                        return reply(i32::from(!req.contains(&signer)), "");
                    }
                    sys.record(if old { "verify old" } else { "verify new" });
                    return reply(
                        i32::from(fault == if old { "invalid old" } else { "invalid new" }),
                        "",
                    );
                }
                assert!(args.contains(&"-d"));
                let kind = if signer == "-" {
                    "Signature=adhoc"
                } else {
                    "Authority=Local Developer"
                };
                let dr = match fault {
                    "implicit DR" => format!("# designated => {DR}"),
                    "missing DR" => String::new(),
                    "duplicate DR" => format!("# designated => {DR}\ndesignated => {DR}"),
                    _ => format!("designated => {DR}"),
                };
                reply(0, format!("Identifier={LABEL}\n{kind}\n{dr}\n"))
            }
            "/bin/launchctl" => {
                sys.record(args[0]);
                match args[0] {
                    "print" if !sys.loaded.get() => reply(113, "Could not find service"),
                    "print" => {
                        let agent = self.agent();
                        let arguments = agent["ProgramArguments"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| v.as_str().unwrap())
                            .collect::<Vec<_>>()
                            .join("\n\t\t");
                        let pid = if sys.pid.get() == 0 {
                            String::new()
                        } else {
                            format!("pid = {}", sys.pid.get())
                        };
                        let program = if fault == "foreign" {
                            PathBuf::from("/foreign")
                        } else {
                            self.binary()
                        };
                        reply(0, format!("gui/501/{LABEL} = {{\n\tpath = {}\n\tprogram = {}\n\targuments = {{\n\t\t{arguments}\n\t}}\n\t{pid}\n}}",self.paths.plist.display(),program.display()))
                    }
                    "bootout" => {
                        assert_eq!(args[1], format!("gui/501/{LABEL}"));
                        if fault == "bootout" {
                            return reply(1, "denied");
                        }
                        sys.unload();
                        if fault == "slow legacy exit" {
                            tokio::time::pause();
                            sys.exits_at.set(Some(
                                tokio::time::Instant::now() + std::time::Duration::from_secs(6),
                            ));
                        }
                        if fault == "stuck" {
                            sys.old_alive.set(true);
                            tokio::time::pause();
                        }
                        reply(0, "")
                    }
                    "bootstrap" => {
                        assert_eq!(args[1], "gui/501");
                        assert_eq!(last, self.paths.plist);
                        let new = fs::read(self.binary())? == b"B";
                        if !new && sys.fail_restore.get() {
                            bail!("restore failed");
                        }
                        if new && fault == "cancel" {
                            sys.entered.notify_one();
                            pending::<()>().await;
                        }
                        if new && fault == "fail activation" {
                            return reply(1, "failed");
                        }
                        if fault == "bootstrap" && (new || sys.next_pid.get() == 0) {
                            return reply(5, "I/O error");
                        }
                        self.start(if new {
                            fault
                        } else if sys.restore_idle.get() {
                            "idle"
                        } else {
                            ""
                        });
                        reply(if fault == "error5 running" { 5 } else { 0 }, "")
                    }
                    other => panic!("unexpected service command: {other}"),
                }
            }
            other => panic!("forbidden command: {other}"),
        }
    }
}

#[tokio::test]
async fn handoff_waits_for_legacy_exit_beyond_five_seconds() {
    let f = Fixture::new();
    f.baseline(Some(KEY)).await;
    f.sys.fault.set("slow legacy exit");
    assert_eq!(f.install(Some(KEY)).await.unwrap(), 2);
    assert_eq!(fs::read(f.binary()).unwrap(), b"B");
    assert_eq!(f.sys.count("bootout"), 1);
    assert_eq!(f.sys.count("bootstrap"), 1);
    assert!(!f.paths.journal.exists());
}

#[tokio::test]
async fn handoff_reobserves_starting_pid_and_verifies_ipc_in_activation_and_rollback() {
    for restore in [false, true] {
        let f = Fixture::new();
        f.baseline(Some(KEY)).await;
        let pid = if restore { 3 } else { 2 };
        f.sys.denied_pid.set(pid);
        f.sys.denials_left.set(1);
        if restore {
            f.sys.fault.set("wrong pid");
            let err = f.install(Some(KEY)).await.unwrap_err();
            assert!(
                err.to_string()
                    .contains("previous installation state restored"),
                "{err:#}"
            );
        } else {
            assert_eq!(f.install(Some(KEY)).await.unwrap(), pid);
        }
        let calls = f.sys.calls.borrow();
        let observed: Vec<_> = calls
            .iter()
            .map(String::as_str)
            .filter(|s| matches!(*s, "EPERM" | "startup PID" | "startup IPC"))
            .collect();
        assert_eq!(
            observed,
            ["EPERM", "startup PID", "startup IPC", "startup PID"]
        );
        assert_eq!(f.sys.pid.get(), pid);
        assert_eq!(
            fs::read(f.binary()).unwrap(),
            if restore { b"A" } else { b"B" }
        );
        assert_eq!(f.sys.count("bootout"), 1 + usize::from(restore));
        assert_eq!(f.sys.count("bootstrap"), 1 + usize::from(restore));
        assert!(!f.paths.journal.exists());
    }
}

#[tokio::test]
async fn handoff_persistent_eperm_keeps_restoration_journal_until_verified_reentry() {
    let f = Fixture::new();
    f.baseline(None).await;
    f.sys.fault.set("wrong pid");
    f.sys.denied_pid.set(3);
    f.sys.denials_left.set(u32::MAX);
    let err = f.install(None).await.unwrap_err();
    assert!(format!("{err:#}").contains("Helper recovery incomplete"));
    assert!(f.paths.journal.exists());
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
    assert!(f.sys.count("EPERM") > 1);
    assert_eq!(f.sys.count("startup IPC"), 0);
    f.sys.denials_left.set(0);
    assert!(f
        .install(None)
        .await
        .unwrap_err()
        .to_string()
        .contains("Recovered"));
    assert_eq!(f.sys.count("startup IPC"), 1);
    assert_eq!(f.sys.count("sign"), 1);
    assert_eq!(f.sys.count("bootout"), 2);
    assert_eq!(f.sys.count("bootstrap"), 2);
    assert!(!f.paths.journal.exists());
}

#[tokio::test]
async fn managed_peer_rejects_spoofed_old_target_before_signing_or_stop() {
    let f = Fixture::new();
    f.baseline(None).await;
    f.sys.fault.set("spoof old");
    let install = f.install(None).await;
    let stop = f.paths.stop(&f).await;
    assert!(install.is_err() && stop.is_err(), "{install:?}, {stop:?}");
    assert_eq!(f.sys.count("sign"), 0);
    assert_eq!(f.sys.count("bootout"), 0);
    assert_eq!(f.sys.count("bootstrap"), 0);
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
}

#[tokio::test]
async fn managed_peer_rejects_spoofed_activation_and_restores_old_helper() {
    let f = Fixture::new();
    f.baseline(None).await;
    f.sys.fault.set("spoof activation");
    assert!(f.install(None).await.is_err());
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
    assert_eq!(f.sys.count("bootstrap"), 2);
    assert_eq!(f.sys.pid.get(), 3);
    assert!(!f.paths.journal.exists());
}

#[tokio::test]
async fn signed_upgrade_checks_leaf_dr_and_plists_before_bootout() {
    let f = Fixture::new();
    f.baseline(Some("Local Developer")).await;
    f.sys.fault.set("error5 running");
    assert_eq!(f.install(Some(KEY)).await.unwrap(), 2);
    assert_eq!(fs::read(f.binary()).unwrap(), b"B");
    assert_eq!(f.agent()["ProgramArguments"][0], json!(f.binary()));
    assert_eq!(f.agent()["ProgramArguments"][5], json!(f.paths.socket));
    assert_eq!(f.sys.count("bootstrap"), 1);
    assert_eq!(f.sys.count("bootout"), 1);
    let calls = f.sys.calls.borrow();
    let pre = &calls[..calls.iter().position(|s| s == "bootout").unwrap()];
    for (name, min) in [
        ("lint", 2),
        ("verify old", 1),
        ("verify new", 1),
        ("leaf", 2),
        ("old DR", 1),
        ("sign", 1),
    ] {
        assert!(
            pre.iter().filter(|s| *s == name).count() >= min,
            "{name}: {calls:?}"
        );
    }
    assert!(!f.paths.journal.exists());
}

#[tokio::test]
async fn preflight_failures_never_stop_or_overwrite_a_running_helper() {
    let f = Fixture::new();
    f.baseline(Some(KEY)).await;
    let before = fs::read(&f.paths.plist).unwrap();
    for (fault, key) in [
        ("", None),
        ("", Some("missing")),
        ("", Some("-")),
        ("ambiguous", Some("Local Developer")),
        ("lookup failed", Some(KEY)),
        ("locked", Some(KEY)),
        ("wrong signer", Some(KEY)),
        ("DR", Some(KEY)),
        ("missing DR", Some(KEY)),
        ("duplicate DR", Some(KEY)),
        ("changed key", Some(OTHER)),
        ("invalid old", Some(KEY)),
        ("invalid new", Some(KEY)),
        ("lint", Some(KEY)),
        ("foreign", Some(KEY)),
        ("changed during signing", Some(KEY)),
    ] {
        f.sys.fault.set(fault);
        assert!(f.install(key).await.is_err(), "{fault}");
        assert_eq!(f.sys.count("bootout"), 0);
        assert_eq!(f.sys.count("bootstrap"), 0);
        assert_eq!(fs::read(f.binary()).unwrap(), b"A");
        assert_eq!(fs::read(&f.paths.plist).unwrap(), before);
        assert!(!f.paths.journal.exists());
    }
}

#[tokio::test]
async fn ad_hoc_migration_and_failed_activation_restore_the_exact_old_files() {
    for fault in ["bootstrap", "bad protocol", "wrong pid", "local", "idle"] {
        let f = Fixture::new();
        f.baseline(None).await;
        let before = fs::read(&f.paths.plist).unwrap();
        f.sys.fault.set(fault);
        let err = f.install(Some(KEY)).await.unwrap_err();
        assert_eq!(fs::read(f.binary()).unwrap(), b"A", "{err:#}");
        assert_eq!(fs::read(&f.paths.plist).unwrap(), before);
        assert_eq!(f.sys.count("sign"), 1);
        assert_eq!(f.sys.count("bootstrap"), 2, "{err:#}");
        assert_eq!(
            f.sys.count("bootout"),
            if fault == "bootstrap" { 1 } else { 2 }
        );
        assert!(f.sys.pid.get() > 1);
        assert!(!f.paths.journal.exists());
    }
}

#[tokio::test]
async fn first_install_failure_removes_only_its_own_files() {
    let f = Fixture::new();
    f.sys.fault.set("bootstrap");
    assert!(f.install(None).await.is_err());
    assert_eq!(f.sys.count("bootstrap"), 1);
    assert_eq!(f.sys.count("bootout"), 0);
    assert!(!f.paths.app.exists() && !f.paths.plist.exists());
    assert!(!f.paths.journal.exists());
    fs::write(&f.paths.socket, b"unrelated").unwrap();
    assert!(f.install(None).await.is_err());
    assert_eq!(fs::read(&f.paths.socket).unwrap(), b"unrelated");
    assert_eq!(f.sys.count("bootstrap"), 1);
}

#[tokio::test]
async fn ad_hoc_to_stable_migration_is_explicit_and_never_downgrades() {
    let f = Fixture::new();
    f.baseline(None).await;
    assert_eq!(f.install(Some(KEY)).await.unwrap(), 2);
    assert_eq!(f.sys.count("old DR"), 0);
    assert_eq!(f.sys.count("leaf"), 1);
    assert!(f.install(None).await.is_err());
    assert_eq!(f.sys.count("bootout"), 1);
    assert_eq!(f.sys.count("sign"), 1);
}

#[tokio::test]
async fn stop_and_install_serialize_across_data_dirs_and_recheck_the_target() {
    use tokio::time::{timeout, Duration};
    let f = Fixture::new();
    let home = f.paths.app.parent().unwrap().parent().unwrap();
    let other = Paths::new(home, f.dir.path().join("different"), 501);
    f.sys.fault.set("pause");
    let contender = async {
        f.sys.entered.notified().await;
        let stop = other.stop(&f);
        tokio::pin!(stop);
        assert!(timeout(Duration::from_millis(25), &mut stop).await.is_err());
        f.sys.resume.notify_one();
        assert!(stop.await.is_err());
        assert!(other.install(&f, &f.exe, None, pending()).await.is_err());
    };
    let (first, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(f.install(None), contender)
    })
    .await
    .unwrap();
    first.unwrap();
    assert_eq!(f.sys.count("sign"), 1);
    assert_eq!(f.sys.count("bootout"), 0);
    assert_eq!(f.sys.count("bootstrap"), 1);
    f.paths.stop(&f).await.unwrap();
    assert_eq!(f.sys.count("bootout"), 1);
    assert!(!f.paths.socket.exists());
}

#[tokio::test]
async fn rollback_distinguishes_unloaded_and_loaded_without_a_pid() {
    for loaded in [false, true] {
        let f = Fixture::new();
        f.baseline(None).await;
        f.paths.stop(&f).await.unwrap();
        f.sys.loaded.set(loaded);
        f.sys.restore_idle.set(loaded);
        f.sys.calls.borrow_mut().clear();
        f.sys.fault.set("fail activation");
        assert!(f.install(None).await.is_err());
        assert_eq!(fs::read(f.binary()).unwrap(), b"A");
        assert_eq!(f.sys.count("bootout"), usize::from(loaded));
        assert_eq!(f.sys.count("bootstrap"), 1 + usize::from(loaded));
        assert_eq!(f.sys.loaded.get(), loaded);
        assert_eq!(f.sys.pid.get(), 0);
        assert!(!f.paths.journal.exists());
    }
}

#[tokio::test]
async fn cancellation_rolls_back_while_holding_the_lock() {
    let f = Fixture::new();
    f.baseline(None).await;
    f.sys.fault.set("cancel");
    let err = f
        .paths
        .install(&f, &f.exe, None, f.sys.entered.notified())
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("cancelled"));
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
    assert!(f.sys.pid.get() > 1);
    assert_eq!(f.sys.count("bootstrap"), 2);
    assert!(!f.paths.journal.exists());
}

async fn interrupt_activation(f: &Fixture) {
    f.sys.fault.set("cancel");
    // Drop the entire future, including the file lock. No cooperative rollback runs.
    tokio::select! {
        _ = f.sys.entered.notified() => (),
        result = f.install(None) => panic!("expected interrupted activation, got {result:?}"),
    }
    assert!(f.paths.journal.exists());
    assert_eq!(fs::read(f.binary()).unwrap(), b"B");
    f.sys.fault.set("");
}

#[tokio::test]
async fn reentry_after_interruption_recovers_without_reapplying_the_request() {
    let f = Fixture::new();
    f.baseline(None).await;
    interrupt_activation(&f).await;
    let err = f.paths.stop(&f).await.unwrap_err();
    assert!(format!("{err:#}").contains("Recovered"));
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
    assert_eq!(f.sys.count("sign"), 1);
    assert_eq!(f.sys.count("bootout"), 1);
    assert_eq!(f.sys.count("bootstrap"), 2);
    assert!(f.sys.pid.get() > 1);
    assert!(!f.paths.journal.exists());
}

#[tokio::test]
async fn rollback_failure_keeps_recovery_paths_and_retries_only_on_reentry() {
    let f = Fixture::new();
    f.baseline(None).await;
    f.sys.fault.set("fail activation");
    f.sys.fail_restore.set(true);
    let err = f.install(None).await.unwrap_err();
    assert!(format!("{err:#}").contains(f.paths.journal.to_str().unwrap()));
    assert!(f.paths.journal.exists());
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
    let tx: Value = serde_json::from_reader(fs::File::open(&f.paths.journal).unwrap()).unwrap();
    let backup = |slot: &str| Path::new(tx[slot]["dir"].as_str().unwrap()).join("previous");
    assert_eq!(
        fs::read(backup("app").join("Contents/MacOS/dcl-cua-helper")).unwrap(),
        b"A"
    );
    assert_eq!(
        fs::read(backup("agent")).unwrap(),
        fs::read(&f.paths.plist).unwrap()
    );
    f.sys.fail_restore.set(false);
    assert!(f
        .install(None)
        .await
        .unwrap_err()
        .to_string()
        .contains("Recovered"));
    assert!(!f.paths.journal.exists());
    assert!(!backup("app").exists() && !backup("agent").exists());
    assert_eq!(f.sys.count("sign"), 1);
    assert!(f.sys.pid.get() > 1);
}

#[tokio::test]
async fn foreign_app_after_interruption_is_not_removed_and_backup_survives() {
    let f = Fixture::new();
    f.baseline(None).await;
    interrupt_activation(&f).await;
    fs::rename(&f.paths.app, f.dir.path().join("displaced")).unwrap();
    fs::create_dir(&f.paths.app).unwrap();
    let marker = f.paths.app.join("foreign");
    fs::write(&marker, b"keep").unwrap();
    let err = f.install(None).await.unwrap_err();
    let tx: Value = serde_json::from_reader(fs::File::open(&f.paths.journal).unwrap()).unwrap();
    let backup = Path::new(tx["app"]["dir"].as_str().unwrap()).join("previous");
    assert!(format!("{err:#}").contains(backup.to_str().unwrap()));
    assert_eq!(
        fs::read(backup.join("Contents/MacOS/dcl-cua-helper")).unwrap(),
        b"A"
    );
    assert_eq!(fs::read(marker).unwrap(), b"keep");
    assert_eq!(f.sys.count("bootstrap"), 1);
}

#[tokio::test]
async fn unload_error_never_switches_the_live_files() {
    let f = Fixture::new();
    f.baseline(None).await;
    f.sys.fault.set("bootout");
    assert!(f.install(None).await.is_err());
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
    assert_eq!(f.sys.count("bootout"), 1);
    assert_eq!(f.sys.count("bootstrap"), 0);
    assert_eq!(f.sys.pid.get(), 1);
    assert!(!f.paths.journal.exists());
}

#[tokio::test]
async fn recovery_leaves_unrelated_staging_files_untouched() {
    let f = Fixture::new();
    f.baseline(None).await;
    interrupt_activation(&f).await;
    let tx: Value = serde_json::from_reader(fs::File::open(&f.paths.journal).unwrap()).unwrap();
    let marker = Path::new(tx["agent"]["dir"].as_str().unwrap()).join("unrelated");
    fs::write(&marker, b"keep").unwrap();
    let err = f.install(None).await.unwrap_err();
    assert!(format!("{err:#}").contains("Recovered"));
    assert_eq!(fs::read(marker).unwrap(), b"keep");
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
}

#[tokio::test]
async fn recovery_of_implicit_dr_for_stable_upgrade() {
    let f = Fixture::new();
    f.baseline(Some(KEY)).await;
    f.sys.fault.set("implicit DR");
    assert_eq!(f.install(Some(KEY)).await.unwrap(), 2);
    assert_eq!(f.sys.count("old DR"), 1);
    assert_eq!(f.sys.count("leaf"), 2);
}

#[tokio::test]
async fn stuck_process_never_allows_a_switch_and_recovers_only_after_exit() {
    let f = Fixture::new();
    f.baseline(None).await;
    f.sys.fault.set("stuck");
    let err = f.install(None).await.unwrap_err();
    tokio::time::resume();
    assert!(format!("{err:#}").contains("timed out waiting for Helper process"));
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
    assert_eq!(f.sys.count("bootout"), 1);
    assert_eq!(f.sys.count("bootstrap"), 0);
    assert!(f.paths.journal.exists());
    f.sys.old_alive.set(false);
    f.sys.fault.set("");
    assert!(f
        .install(None)
        .await
        .unwrap_err()
        .to_string()
        .contains("Recovered"));
    assert_eq!(f.sys.count("bootstrap"), 1);
    assert_eq!(f.sys.count("sign"), 1);
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
}

#[tokio::test]
async fn interrupted_first_install_only_cleans_its_target_on_matching_reentry() {
    let f = Fixture::new();
    fs::write(&f.exe, b"B").unwrap();
    interrupt_activation(&f).await;
    let home = f.paths.app.parent().unwrap().parent().unwrap();
    let other = Paths::new(home, f.dir.path().join("another"), 501);
    assert!(other
        .stop(&f)
        .await
        .unwrap_err()
        .to_string()
        .contains("another socket"));
    assert!(f.paths.journal.exists() && f.paths.app.exists());
    assert!(f
        .paths
        .stop(&f)
        .await
        .unwrap_err()
        .to_string()
        .contains("Recovered"));
    assert!(!f.paths.journal.exists() && !f.paths.app.exists() && !f.paths.plist.exists());
    assert_eq!(f.sys.count("bootout"), 0);
    assert_eq!(f.sys.count("bootstrap"), 1);
}

#[tokio::test]
async fn interrupted_between_plist_renames_restores_both_files() {
    let f = Fixture::new();
    f.baseline(None).await;
    let old = fs::read(&f.paths.plist).unwrap();
    interrupt_activation(&f).await;
    let tx: Value = serde_json::from_reader(fs::File::open(&f.paths.journal).unwrap()).unwrap();
    let stage = Path::new(tx["agent"]["dir"].as_str().unwrap());
    fs::rename(&f.paths.plist, stage.join("agent.plist")).unwrap();
    assert!(f
        .install(None)
        .await
        .unwrap_err()
        .to_string()
        .contains("Recovered"));
    assert_eq!(fs::read(f.binary()).unwrap(), b"A");
    assert_eq!(fs::read(&f.paths.plist).unwrap(), old);
    assert!(f.sys.pid.get() > 1);
    assert_eq!(f.sys.count("sign"), 1);
    assert_eq!(f.sys.count("bootout"), 1);
}

#[tokio::test]
async fn foreign_socket_is_not_taken_over_even_when_the_protocol_matches() {
    let f = Fixture::new();
    f.start("");
    f.sys.loaded.set(false);
    assert!(f.install(Some(KEY)).await.is_err());
    assert!(f.paths.stop(&f).await.is_err());
    assert!(f.paths.socket.exists());
    assert_eq!(f.sys.count("lookup"), 0);
    assert_eq!(f.sys.count("sign"), 0);
    assert_eq!(f.sys.count("bootout"), 0);
    assert_eq!(f.sys.count("bootstrap"), 0);
}
