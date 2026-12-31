//! Local CLI entry points. Neither startup nor viewing a handoff calls a model.
use crate::{session::Session, terminal::input::TerminalInput};
use anyhow::{bail, ensure, Context, Result};
use deepseek_code_core::{
    permissions::{PermissionContext, PermissionResult},
    remote_project::Project,
    services::handoff::{self, Document, FILE},
    tools::tasks::read_session_todos,
};
use serde_json::json;

fn permission(session: &Session, tool: &str) -> PermissionResult {
    session.permissions.check_permission(&PermissionContext {
        mcp_read_only: false,
        tool_name: tool.into(),
        tool_input: json!({"file_path":session.workspace.join(FILE)}),
        conversation_id: session.id.clone(),
        user_id: None,
        workspace_path: Some(session.workspace.to_string_lossy().into()),
    })
}

pub(crate) fn startup(session: &Session, resume: bool, display: bool) {
    if session.is_missing_workspace()
        || session.binding_state().observation_only
        || Project::of(&session.workspace).is_some()
        || !matches!(permission(session, "Read"), PermissionResult::Granted)
        || (!display && resume)
    {
        return;
    }
    match session
        .selected_session()
        .and_then(|db| handoff::load(&db, &session.workspace, resume))
    {
        Ok(Some(preview)) if display => command_eprintln!("{preview}"),
        Err(error) if display => command_eprintln!("Skipped {FILE}: {error:#}"),
        _ => {}
    }
}

async fn authorize(session: &Session, tool: &str, input: Option<&mut TerminalInput>) -> Result<()> {
    match permission(session, tool) {
        PermissionResult::Granted => return Ok(()),
        PermissionResult::Denied(reason) => bail!("{tool} {FILE} denied: {reason}"),
        PermissionResult::RequiresConfirmation(_) => {}
    }
    let reader = input.context("Handoff needs interactive permission")?;
    let mode = session.permissions.mode_snapshot();
    let prompt = format!(
        "Allow {tool} {}? [y/N] ",
        session.workspace.join(FILE).display()
    );
    let answer = tokio::select! {
        line = reader.read_answer(&prompt) => line?.context("Input closed")?,
        _ = crate::signals::interrupted() => bail!("Handoff cancelled"),
    };
    ensure!(
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
        "Handoff cancelled"
    );
    ensure!(
        mode == session.permissions.mode_snapshot()
            && !matches!(permission(session, tool), PermissionResult::Denied(_)),
        "Permissions changed; retry /handoff"
    );
    Ok(())
}

pub(crate) async fn run(
    session: &Session,
    argument: &str,
    mut input: Option<&mut TerminalInput>,
) -> Result<String> {
    session.ensure_writable_workspace("/handoff")?;
    ensure!(
        Project::of(&session.workspace).is_none(),
        "Handoff requires a local workspace"
    );
    let focus = argument.trim();
    let mode = session.permissions.mode_snapshot();
    authorize(session, "Read", input.as_deref_mut()).await?;
    if focus == "show" {
        return Document::open(&session.workspace)?
            .text()
            .context("No handoff.md in this workspace");
    }
    ensure!(
        !session.binding_state().observation_only,
        "Cannot update handoff while observing"
    );
    if focus == "load" {
        return handoff::load(&session.selected_session()?, &session.workspace, false)?
            .context("No handoff.md in this workspace");
    }
    ensure!(
        session.permission_mode() != "plan",
        "Cannot write handoff.md in plan mode"
    );
    let document = Document::open(&session.workspace)?;
    let history = session.store.history(&session.id)?;
    ensure!(!history.is_empty(), "No conversation to hand off yet");
    authorize(session, "Write", input.as_deref_mut()).await?;
    let provider = session.selected_provider().await?;
    let todos = read_session_todos(&session.paths.data_dir, &session.id);
    let started = std::time::Instant::now();
    let interactive = input.is_some();
    let mut cancel = match input {
        Some(reader) => reader.watch_cancel()?,
        None => None,
    };
    let activity = activity(&provider.model.id, history.len(), todos.len(), focus);
    let generate = handoff::generate(&document, &session.id, provider, &history, &todos, focus);
    let generate = async {
        if interactive {
            let plain = format!("Writing {FILE} · Esc to cancel");
            crate::hook_progress::working(&activity, &plain, generate).await
        } else {
            generate.await
        }
    };
    let text = tokio::select! {
        biased;
        _ = crate::signals::interrupted() => bail!("Handoff cancelled; file unchanged"),
        _ = crate::repl::wait_for_cancel(cancel.as_mut()) => bail!("Handoff cancelled; file unchanged"),
        result = generate => result?,
    };
    ensure!(
        session.permissions.mode_snapshot() == mode
            && !matches!(permission(session, "Write"), PermissionResult::Denied(_)),
        "Permissions changed; file unchanged"
    );
    document.save(&text)?;
    if !interactive {
        return Ok(format!(
            "Saved {FILE} for the next session · /handoff show to review"
        ));
    }
    Ok(format!(
        "{}Saved {FILE} · {} lines · {}\n  ⎿  The next session in this folder reads it · /handoff show to review",
        crate::terminal::change_view::FINISHED_MARKER,
        text.lines().count(),
        crate::terminal::progress::human_duration(started.elapsed()),
    ))
}

/// The live status while the notes are written: what goes into them.
fn activity(model: &str, messages: usize, todos: usize, focus: &str) -> String {
    let count = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    // Rows are split at " · ", so the counts share a row with a comma.
    let mut size = count(messages, "message");
    if todos > 0 {
        size.push_str(&format!(", {}", count(todos, "todo")));
    }
    let mut text = format!(
        "{}{model} · {size}",
        crate::terminal::progress::compaction::NOTES
    );
    if !focus.is_empty() {
        let focus = focus.split_whitespace().collect::<Vec<_>>().join(" ");
        text.push_str(&format!(" · Focus: {}", focus.replace(" · ", ", ")));
    }
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_live_status_names_the_model_the_size_and_the_focus() {
        assert_eq!(
            super::activity("gpt", 1, 0, ""),
            "Writing handoff.md: gpt · 1 message"
        );
        assert_eq!(
            super::activity("gpt", 48, 3, "the login\nbug · tests"),
            "Writing handoff.md: gpt · 48 messages, 3 todos · Focus: the login bug, tests"
        );
    }
}
