use super::super::status::status_from_probe;
use super::*;
use agent::{Service, LAUNCHCTL};
use tokio::time::Instant;
use transaction::{id, Id};

const BUDGET: Duration = Duration::from_secs(15);
const GRACE: Duration = Duration::from_secs(2);

#[derive(Serialize)]
pub(crate) struct Report {
    #[serde(flatten)]
    status: Value,
    pub state: &'static str,
    pub actions: Vec<&'static str>,
    pub next_step: String,
    missing_permissions: Vec<&'static str>,
    #[serde(skip)]
    verified: Option<(Id, Id)>,
}

impl Report {
    fn new(socket: &Path) -> Self {
        Self {
            status: json!({"socket":socket.display().to_string(),"running":false,"compatibility":"unknown"}),
            state: "unmanaged",
            next_step: String::new(),
            actions: Vec::new(),
            missing_permissions: Vec::new(),
            verified: None,
        }
    }

    pub(crate) async fn unmanaged(socket: &Path, probe: bool, reason: String) -> Self {
        let mut report = Self::new(socket);
        if probe {
            report.set_probe(socket, ipc::probe_helper(socket).await);
        }
        report.set("unmanaged", reason);
        report
    }

    pub(crate) fn exit_code(&self) -> i32 {
        i32::from(self.state != "ready")
    }

    fn set(&mut self, state: &'static str, next: impl Into<String>) {
        self.state = state;
        self.next_step = next.into();
    }

    fn set_probe(&mut self, socket: &Path, probe: ipc::HelperProbe) {
        self.status = status_from_probe(socket, probe);
        // The generic status hint to install is not appropriate while recovering.
        self.status.as_object_mut().unwrap().remove("hint");
        self.missing_permissions.clear();
    }

    fn permissions(&mut self) {
        let diag = &self.status["diagnostics"];
        let (Some(ax), Some(sr), Some(locked)) = (
            diag["accessibility_trusted"].as_bool(),
            diag["screen_recording_granted"].as_bool(),
            diag["screen_locked"].as_bool(),
        ) else {
            self.set(
                "diagnostics_failed",
                "Helper permission diagnostics are incomplete.",
            );
            return;
        };
        if !ax {
            self.missing_permissions.push("accessibility");
        }
        if !sr {
            self.missing_permissions.push("screen_recording");
        }
        if locked {
            self.set("screen_locked", "Unlock the macOS desktop and check again.");
        } else if !self.missing_permissions.is_empty() {
            self.set(
                "needs_permission",
                format!(
                    "Run `dcl cua setup` for DeepSeek Computer Use: {}.",
                    self.missing_permissions.join(", ")
                ),
            );
        } else if diag["ready"] == true {
            self.set("ready", "Helper is ready.");
        } else {
            self.set(
                "diagnostics_failed",
                "Helper does not report ready; check its diagnostics.",
            );
        }
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Ensure,
    Observe,
    Refresh(u32),
}

impl Paths {
    pub(crate) async fn ensure(
        &self,
        sys: &impl System,
        cancel: impl Future<Output = ()>,
    ) -> Report {
        self.manage(sys, Mode::Ensure, cancel).await
    }

    async fn manage(
        &self,
        sys: &impl System,
        mode: Mode,
        cancel: impl Future<Output = ()>,
    ) -> Report {
        let mut report = Report::new(&self.socket);
        let result = tokio::select! {
            biased;
            _ = cancel => {report.set("cancelled", "Cancelled; check `dcl cua helper status` before retrying."); Ok(())},
            _ = sleep(BUDGET) => {report.set("timeout", "Timed out; check `dcl cua helper status` before retrying."); Ok(())},
            result = self.recover_service(sys, mode, &mut report) => result,
        };
        if let Err(err) = result {
            report.set(
                "repair_required",
                format!("{err:#}. Check the installation before using `dcl cua helper install`."),
            );
        }
        if report.actions.contains(&"kickstart -k") {
            report.next_step.push_str(" Refresh the AX tree and element indices. Delivery of pending input is uncertain; do not replay it.");
        }
        report
    }

    // Only a verified installation with a missing or unresponsive endpoint can
    // request recovery. A protocol, diagnostics or identity error is terminal.
    async fn observe(&self, sys: &impl System, report: &mut Report) -> Result<Option<Service>> {
        let node = self.socket_id()?;
        report.set_probe(&self.socket, self.managed_probe(sys).await);
        ensure!(
            id(&self.journal)?.is_none(),
            "unfinished installation; use the original data directory for recovery"
        );
        let files = self.installed_files()?;
        let (Some(app), Some(plist)) = files else {
            report.set(
                "not_installed",
                "Run `dcl cua helper install` to install the Helper.",
            );
            return Ok(None);
        };
        if let Some(previous) = report.verified {
            ensure!(
                previous == (app, plist),
                "installation changed during recovery"
            );
        } else {
            signing::verify_bundle(sys, &self.app).await?;
            report.verified = Some((app, plist));
        }
        let service = self.service(sys).await;
        if !service.as_ref().is_ok_and(|job| job.loaded)
            && command(sys, LAUNCHCTL, &["print", &self.domain])
                .await?
                .code
                != 0
        {
            report.set("no_gui", "Log in to the macOS Aqua desktop first.");
            return Ok(None);
        }
        let service = match service {
            Ok(job) => job,
            Err(err) => {
                report.set(
                    "unmanaged",
                    format!("Cannot confirm LaunchAgent ownership: {err:#}"),
                );
                return Ok(None);
            }
        };
        ensure!(
            self.installed_files()? == files && id(&self.journal)?.is_none(),
            "installation changed during inspection"
        );
        let ping = &report.status["ping"];
        let reason = report.status["reason"].as_str();
        if service
            .pid
            .is_some_and(|pid| !ping.is_null() && ping["pid"] != pid)
            || (!ping.is_null() && ping["platform"] != "macos")
            || (service.pid.is_none() && (node.is_some() || !ping.is_null()))
            || matches!(reason, Some("identity_mismatch" | "pid_changed"))
        {
            report.set(
                "unmanaged",
                "The socket does not belong to this Aqua Helper.",
            );
            return Ok(None);
        }
        if self.socket_id()? != node {
            report.set(
                "unmanaged",
                "Socket changed during inspection; check status again.",
            );
            return Ok(None);
        }
        if let Some(pid) = service.pid {
            if !sys.alive(pid)? {
                report.set(
                    "unmanaged",
                    "Cannot verify the launchd process; check status again.",
                );
                return Ok(None);
            }
        }
        match reason {
            None => report.permissions(),
            Some("unsupported_protocol") => report.set(
                "incompatible",
                "Incompatible Helper protocol; check the installed version.",
            ),
            Some("not_found") if node.is_none() => {
                report.set(
                    "connection_failed",
                    "No socket; run `dcl cua helper ensure`.",
                );
                return Ok(Some(service));
            }
            Some("timeout") if ping.is_null() && service.pid.is_some() => {
                // A stalled socket cannot self-identify. Require the kernel's peer
                // PID before considering a restart, not just a matching pathname.
                let peer = tokio::net::UnixStream::connect(&self.socket)
                    .await?
                    .peer_cred()?;
                if peer.pid().map(|p| p as u32) != service.pid || self.socket_id()? != node {
                    report.set(
                        "unmanaged",
                        "Unresponsive socket belongs to another process.",
                    );
                    return Ok(None);
                }
                report.set(
                    "connection_failed",
                    "Helper is not responding; run `dcl cua helper ensure`.",
                );
                return Ok(Some(service));
            }
            Some(_) if !ping.is_null() => report.set(
                "diagnostics_failed",
                "Helper ping succeeded but its diagnostics failed.",
            ),
            Some(_) => report.set(
                "connection_failed",
                "Cannot verify the socket; check `dcl cua helper status`.",
            ),
        }
        Ok(None)
    }

    async fn recover_service(
        &self,
        sys: &impl System,
        mode: Mode,
        report: &mut Report,
    ) -> Result<()> {
        let initial = self.observe(sys, report).await?;
        let refresh = match mode {
            Mode::Observe => return Ok(()),
            Mode::Ensure if initial.is_none() => return Ok(()),
            Mode::Ensure => None,
            Mode::Refresh(pid)
                if report.state == "needs_permission" && report.status["ping"]["pid"] == pid =>
            {
                Some(pid)
            }
            Mode::Refresh(_) => return Ok(()),
        };
        // No lock (not even a newly created lock file) on read-only paths.
        // Unlike install/stop this lock must never implicitly roll back a journal.
        let _guard = self.management_lock().await?;
        report.verified = None;
        let current = self.observe(sys, report).await?;
        let pid = if let Some(pid) = refresh {
            if report.state != "needs_permission" || report.status["ping"]["pid"] != pid {
                return Ok(());
            }
            pid
        } else {
            let Some(mut job) = current else {
                return Ok(());
            };
            let mut startup_exit = None;
            if job.pid.is_none() {
                let out = if job.loaded {
                    report.actions.push("kickstart");
                    command(sys, LAUNCHCTL, &["kickstart", &self.label()]).await?
                } else {
                    let plist = text(&self.plist)?;
                    report.actions.push("bootstrap");
                    command(sys, LAUNCHCTL, &["bootstrap", &self.domain, plist]).await?
                };
                if !matches!(out.code, 0 | 5) {
                    report.set(
                        "start_failed",
                        format!(
                            "launchctl failed (exit {}). Check the Aqua session.",
                            out.code
                        ),
                    );
                    return Ok(());
                }
                startup_exit = Some(out.code);
            }
            let mut until = Instant::now() + GRACE;
            loop {
                sleep(Duration::from_millis(150)).await;
                let Some(next) = self.observe(sys, report).await? else {
                    return Ok(());
                };
                if next.pid != job.pid {
                    until = Instant::now() + GRACE;
                }
                job = next;
                if Instant::now() >= until {
                    break;
                }
            }
            let Some(pid) = job.pid else {
                report.set(
                    "start_failed",
                    format!(
                        "No launchd PID after startup{}. Check the Aqua session and Helper logs.",
                        startup_exit
                            .map(|code| format!(" (exit {code})"))
                            .unwrap_or_default()
                    ),
                );
                return Ok(());
            };
            pid
        };
        report.actions.push("kickstart -k");
        let out = command(sys, LAUNCHCTL, &["kickstart", "-k", &self.label()]).await?;
        if matches!(out.code, 0 | 5) {
            let until = Instant::now() + WAIT;
            while Instant::now() < until {
                sleep(Duration::from_millis(150)).await;
                let waiting = self.observe(sys, report).await?;
                // launchd may report the replacement before it binds. The old
                // socket can temporarily refuse connections; never unlink it.
                if report.status["reason"] == "connection_refused" {
                    continue;
                }
                if waiting.is_none() && report.status["ping"]["pid"] != pid {
                    return Ok(());
                }
            }
        }
        report.set(
            "restart_failed",
            format!(
                "No verified replacement PID and IPC after kickstart (exit {}). Check Helper logs.",
                out.code
            ),
        );
        Ok(())
    }

    pub(crate) async fn run_setup(
        &self,
        sys: &impl System,
        no_wait: bool,
        interactive: bool,
        confirm: impl Future<Output = bool>,
        cancel: impl Future<Output = ()>,
    ) -> Report {
        tokio::pin!(cancel);
        let mut report = self.manage(sys, Mode::Observe, &mut cancel).await;
        if report.state != "needs_permission" {
            return report;
        }
        let pid = report.status["ping"]["pid"].as_u64().unwrap() as u32;
        println!(
            "Enable DeepSeek Computer Use.app in System Settings → Privacy & Security: {}.",
            report.missing_permissions.join(", ")
        );
        for kind in report.missing_permissions.clone() {
            let requested = tokio::select! {
                biased;
                _ = &mut cancel => {report.set("cancelled","Setup cancelled.");return report;},
                result = timeout(BUDGET,ipc::request_helper_permission(&self.socket,pid,kind)) => result,
            };
            if !matches!(requested, Ok(Ok(()))) {
                report.set("request_failed", "Cannot confirm the permission request. Check Helper status and System Settings before retrying.");
                return report;
            }
        }
        // `opened` is not an authorization decision. Only fresh diagnostics count.
        report = self.manage(sys, Mode::Observe, &mut cancel).await;
        if no_wait || !interactive {
            return report;
        }
        tokio::pin!(confirm);
        let deadline = Instant::now() + Duration::from_secs(120);
        while report.state == "needs_permission" && report.status["ping"]["pid"] == pid {
            tokio::select! {
                biased;
                _ = &mut cancel => {report.set("cancelled","Setup cancelled.");break;},
                _ = tokio::time::sleep_until(deadline) => break,
                yes = &mut confirm => {
                    if yes { return self.manage(sys,Mode::Refresh(pid),&mut cancel).await; }
                    break;
                },
                _ = sleep(GRACE) => report=self.manage(sys,Mode::Observe,&mut cancel).await,
            }
        }
        report
    }
}
