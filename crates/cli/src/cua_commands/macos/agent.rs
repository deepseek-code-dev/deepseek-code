use super::*;
use transaction::{id, Id};

pub(super) const LAUNCHCTL: &str = "/bin/launchctl";
// launchd gives the retiring job five seconds before killing it. Allow another
// five for the PID and socket to disappear, including on rollback of older builds.
const EXIT_WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Service {
    pub loaded: bool,
    pub pid: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Target {
    pub service: Service,
    pub socket: Option<Id>,
    pub app: Option<Id>,
    pub plist: Option<Id>,
}

impl Paths {
    pub(super) fn label(&self) -> String {
        format!("{}/{LABEL}", self.domain)
    }

    pub(super) async fn service(&self, sys: &impl System) -> Result<Service> {
        let out = command(sys, LAUNCHCTL, &["print", &self.label()]).await?;
        if out.code == 113 && out.text.contains("Could not find service") {
            return Ok(Service {
                loaded: false,
                pid: None,
            });
        }
        ensure!(
            out.code == 0,
            "cannot query Aqua LaunchAgent (exit {}); check the GUI login session",
            out.code
        );
        let field = |prefix: &str| out.text.lines().find_map(|s| s.trim().strip_prefix(prefix));
        let args: Vec<_> = out
            .text
            .lines()
            .map(str::trim)
            .skip_while(|s| *s != "arguments = {")
            .skip(1)
            .take_while(|s| *s != "}")
            .collect();
        ensure!(
            out.text
                .lines()
                .next()
                .is_some_and(|s| s.trim() == format!("{} = {{", self.label()))
                && field("path = ") == Some(text(&self.plist)?)
                && field("program = ") == Some(text(&self.executable())?)
                && json!(args) == self.agent_plist()?["ProgramArguments"],
            "refusing to manage a different LaunchAgent program, plist or socket"
        );
        let pid = field("pid = ").map(str::parse::<u32>).transpose()?;
        ensure!(
            !pid.is_some_and(|p| p == 0 || p > i32::MAX as u32),
            "invalid launchd PID"
        );
        Ok(Service { loaded: true, pid })
    }

    pub(super) fn socket_id(&self) -> Result<Option<Id>> {
        let node = id(&self.socket)?;
        if node.is_some() {
            ensure!(
                fs::symlink_metadata(&self.socket)?.file_type().is_socket(),
                "refusing to replace a non-socket"
            );
        }
        Ok(node)
    }

    pub(super) fn installed_files(&self) -> Result<(Option<Id>, Option<Id>)> {
        let app = id(&self.app)?;
        let plist = id(&self.plist)?;
        ensure!(
            app.is_some() == plist.is_some(),
            "incomplete Helper installation; inspect App and plist before replacing either"
        );
        if app.is_some() {
            ensure!(self.plist.is_file(), "expected a regular LaunchAgent plist");
            self.validate_agent(&self.plist)?;
            for part in [
                "Contents",
                "Contents/MacOS",
                "Contents/Info.plist",
                "Contents/MacOS/dcl-cua-helper",
            ] {
                ensure!(
                    id(&self.app.join(part))?.is_some(),
                    "incomplete Helper bundle"
                );
            }
            ensure!(
                self.app.join("Contents/Info.plist").is_file() && self.executable().is_file(),
                "expected regular Helper executable and Info.plist files"
            );
        }
        Ok((app, plist))
    }

    // Both frames are self-reported. Bind their PID to the original connection
    // before comparing it to launchd; reconnecting could verify a different peer.
    pub(super) async fn managed_probe(&self, sys: &impl System) -> ipc::HelperProbe {
        let (mut probe, peer) = sys.probe_with_peer(&self.socket).await;
        if let Some(ping) = &probe.ping {
            if !peer.is_some_and(|pid| ping["pid"] == pid) {
                probe.result = Err(ipc::ProbeError::IdentityMismatch);
            }
        }
        probe
    }

    // Verify both the on-disk job and the loaded job, then match the live PID.
    pub(super) async fn inspect(&self, sys: &impl System) -> Result<Target> {
        let (app, plist) = self.installed_files()?;
        let service = self.service(sys).await?;
        ensure!(
            !service.loaded || app.is_some(),
            "unmanaged LaunchAgent already loaded"
        );
        let socket = self.socket_id()?;
        let probe = self.managed_probe(sys).await;
        if let Some(pid) = service.pid {
            probe.result.context("cannot confirm the running Helper")?;
            ensure!(
                sys.alive(pid)? && probe.ping.as_ref().is_some_and(|p| p["pid"] == pid),
                "socket does not belong to the LaunchAgent PID"
            );
        } else {
            ensure!(
                socket.is_none() && probe.result.is_err_and(|e| e.is_absent()),
                "refusing to take over an unmanaged socket"
            );
        }
        ensure!(
            socket == self.socket_id()?,
            "Helper socket changed during inspection"
        );
        Ok(Target {
            service,
            socket,
            app,
            plist,
        })
    }

    pub(super) async fn unload(&self, sys: &impl System, target: &Target) -> Result<()> {
        ensure!(
            self.service(sys).await? == target.service
                && self.socket_id()? == target.socket
                && id(&self.app)? == target.app
                && id(&self.plist)? == target.plist,
            "LaunchAgent changed before unload"
        );
        if target.service.loaded {
            checked(sys, LAUNCHCTL, &["bootout", &self.label()]).await?;
        }
        self.wait_for_exit(sys, target.service.pid, target.socket)
            .await
    }

    pub(super) async fn wait_for_exit(
        &self,
        sys: &impl System,
        pid: Option<u32>,
        socket: Option<Id>,
    ) -> Result<()> {
        timeout(EXIT_WAIT, async {
            loop {
                if !self.service(sys).await?.loaded
                    && !pid.map(|p| sys.alive(p)).transpose()?.unwrap_or(false)
                {
                    if let Some(current) = self.socket_id()? {
                        ensure!(
                            Some(current) == socket,
                            "socket changed while unloading; leaving it untouched"
                        );
                        if ipc::probe_helper(&self.socket)
                            .await
                            .result
                            .is_err_and(|e| e.is_absent())
                        {
                            ensure!(self.socket_id()? == socket, "socket changed before cleanup");
                            fs::remove_file(&self.socket)?;
                            return Ok(());
                        }
                    } else {
                        return Ok(());
                    }
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .context("timed out waiting for Helper process and socket to exit")?
    }

    pub(super) async fn bootstrap(&self, sys: &impl System, running: bool) -> Result<Service> {
        ensure!(
            !self.service(sys).await?.loaded && self.socket_id()?.is_none(),
            "target already occupied before bootstrap"
        );
        self.validate_agent(&self.plist)?;
        let out = command(
            sys,
            LAUNCHCTL,
            &["bootstrap", &self.domain, text(&self.plist)?],
        )
        .await?;
        ensure!(
            matches!(out.code, 0 | 5),
            "launchctl bootstrap failed (exit {})",
            out.code
        );
        // Exit 5 can also mean the job actually started. Inspect, never bootstrap twice.
        self.wait_ready(sys, running)
            .await
            .with_context(|| format!("Helper failed to activate (bootstrap exit {})", out.code))
    }

    pub(super) async fn wait_ready(&self, sys: &impl System, running: bool) -> Result<Service> {
        let mut denied = None;
        timeout(WAIT, async {
            loop {
                let service = self.service(sys).await?;
                denied = None;
                if let Some(pid) = service.pid {
                    match sys.alive(pid) {
                        // launchd can publish a PID before kill(pid, 0) is permitted.
                        // Re-read the job; this observation proves neither life nor death.
                        Err(err)
                            if err
                                .downcast_ref::<std::io::Error>()
                                .and_then(|e| e.raw_os_error())
                                == Some(libc::EPERM) =>
                        {
                            denied = Some(
                                err.context(format!("cannot verify starting Helper PID {pid}")),
                            );
                        }
                        Err(err) => return Err(err),
                        Ok(false) => (),
                        Ok(true) => {
                            let probe = self.managed_probe(sys).await;
                            match probe.result {
                                Ok(info) => {
                                    ensure!(
                                        probe.ping.as_ref().is_some_and(|p| p["pid"] == pid)
                                            && info.diagnostics.is_some(),
                                        "Helper IPC and LaunchAgent PID disagree"
                                    );
                                    ensure!(
                                        self.service(sys).await? == service && sys.alive(pid)?,
                                        "Helper changed during activation"
                                    );
                                    // Missing permissions and a locked screen do not invalidate an installation.
                                    return Ok(service);
                                }
                                Err(err) if err.is_absent() => (),
                                Err(err) => return Err(err.into()),
                            }
                        }
                    }
                } else if service.loaded && !running {
                    return Ok(service);
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .map_err(|elapsed| denied.unwrap_or_else(|| elapsed.into()))
        .context("timed out waiting for launchd PID and Helper diagnostics")?
    }
}
