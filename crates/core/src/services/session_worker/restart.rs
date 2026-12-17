//! Replacement frontend: compare both loaded images, not the install path.
use super::*;
use crate::{
    db::session_store::SessionDb, executable::loaded_build,
    native_engine::session_binding::BindingSnapshot,
};

fn matches_build(worker: &Worker) -> Result<bool> {
    let build = loaded_build(std::process::id())?;
    let supervisor = loaded_build(worker.supervisor_pid.context("Missing supervisor PID")?)?;
    let engine = loaded_build(worker.child_pid.context("Missing engine PID")?)?;
    #[cfg(target_os = "macos")]
    return Ok(supervisor == build && engine == build);
    #[cfg(target_os = "linux")]
    Ok(build.matches(&supervisor)? && build.matches(&engine)?)
}

pub(super) fn reserve_idle(
    worker: &Worker,
    owner: &SessionDb,
) -> Result<crate::services::session_messages::ExecutionLease> {
    owner.check_worker_handoff()?;
    // A published/granted Submit does not own execution until later. Do not
    // steal that lease. Prepared submissions hold this fence shared; after
    // publication their active marker is visible. Never hold the global fence
    // across IPC, shutdown or process startup.
    let _publication = jobs::job_publication_fence(&worker.root, true)?;
    ensure!(
        !directory(worker).join("active.json").try_exists()?,
        "Session has an admitted turn"
    );
    owner.acquire_execution().context("Session is in use")
}

/// Never start a host just because a terminal resumed. Only a live worker of
/// this installation, after an explicit relaunch, is eligible for replacement.
pub async fn refresh_after_restart(owner: &SessionDb, binding: &BindingSnapshot) -> Result<()> {
    let (root, session) = (owner.data_dir(), owner.id());
    let base = worker_path(root, session)?;
    if !base.try_exists()? {
        return Ok(());
    }
    let _startup = recovery::startup_lock(&base)?;
    let Some(worker) = current(root, session)? else {
        return Ok(());
    };
    let executable = crate::executable::installed()?;
    if worker.executable != executable {
        return Ok(()); // Desktop or another explicit launcher owns this host.
    }
    ensure!(
        worker.root == root && directory(&worker).parent() == Some(&base),
        "Worker location changed"
    );
    if worker.status == "stopped" {
        return wait_for_worker_stopped(&worker, SHUTDOWN_WAIT_TIMEOUT).await;
    }
    ensure!(worker.status == "running", "Worker is not ready");
    ensure!(
        worker_session(&worker)?.address() == owner.address(),
        "Worker incarnation changed"
    );
    if matches_build(&worker)? {
        return Ok(());
    }

    // A direct executor also owns this lease. Hold it across the checks and
    // shutdown so a turn can't run tools and create new background work in
    // between. The old host itself serializes Shutdown with Submit and refuses
    // active turns (including unpublished ones) and managed shell tasks.
    ensure!(!binding.observation_only, "Provider binding is read-only");
    let _lease = reserve_idle(&worker, owner)?;
    let selected = owner.observe_provider()?;
    ensure!(
        selected.pending.is_none()
            && selected.generation == binding.generation
            && selected.matches(binding)?,
        "Provider binding changed"
    );
    let ping = call(&worker, &Request::Ping).await?;
    ensure!(
        ping.supports_foreground_submit(),
        "Unknown legacy worker; wait for its idle exit"
    );
    ensure!(
        jobs::owned_by_session(root, owner)?
            .iter()
            .all(|job| job.finished_ms.is_some()),
        "Session has unfinished worker jobs"
    );
    let tasks =
        crate::tools::tasks::execute_for_session("TaskList", serde_json::json!({}), root, session)?;
    ensure!(
        !tasks["tasks"]
            .as_array()
            .context("Missing task list")?
            .iter()
            .any(|t| {
                ["managed_shell", "monitor", "toolscript_job"]
                    .iter()
                    .any(|k| t["metadata"][*k] == true)
                    && !matches!(
                        t["status"].as_str(),
                        Some("completed" | "cancelled" | "failed")
                    )
            }),
        "Session has unfinished background tasks"
    );
    ensure!(
        !crate::services::async_hooks::has_live_owner(root, session)?,
        "Session has background hooks"
    );
    ensure!(
        bash_session(root, session, false).await? == Some(false)
            && edit_session(root, session, false).await? == Some(false),
        "Worker holds a process-local permission grant; revoke it before upgrading"
    );

    crate::foreground::check()?;
    shutdown_worker(&worker).await?;
    let next = start_worker(root, &executable, session, &worker.workspace, Some(owner)).await?;
    ensure!(
        matches_build(&next)?,
        "Installation changed again while starting the worker"
    );
    call(
        &next,
        &Request::SetBinding {
            binding: binding.clone(),
        },
    )
    .await?;
    Ok(())
}
