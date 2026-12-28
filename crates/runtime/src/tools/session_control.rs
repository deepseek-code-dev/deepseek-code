//! Control an existing session through the same durable queue as `sessions send`.
//! Discovery does not open transcripts or confer authority to send a directive.
use super::ToolDefinition;
use crate::db::session_store::{SessionDb, Stores};
use crate::services::{background_sessions, input_queue::QueueMode, session_messages};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub(super) fn list_definition() -> ToolDefinition {
    ToolDefinition {
        name: "ListSessions".into(),
        summary: Some("Get the current session ID or find other DCL sessions".into()),
        description: "Use scope=current for your own session (sessions[0].id). Otherwise find other DCL code sessions, newest first, in this project (default) or across projects (scope=all). Metadata only, no messages. Use another session's full ID with SessionSend. A match is not permission to run tasks in another project.".into(),
        input_schema: json!({"type":"object","additionalProperties":false,"properties":{
            "scope":{"type":"string","enum":["project","all","current"],"default":"project"},
            "query":{"type":"string","description":"ID prefix or text in the title"},
            "project":{"type":"string","description":"Project name or ID"},
            "status":{"type":"string","enum":["running","idle","closed"]},
            "limit":{"type":"integer","minimum":1,"maximum":100,"default":20}
        }})
    }
}

pub(super) fn send_definition() -> ToolDefinition {
    ToolDefinition {
        name: "SessionSend".into(),
        summary: Some("Wake or steer an existing DCL session and optionally notify on completion".into()),
        description: "Send one generated instruction to the full session ID from ListSessions. An open idle CLI wakes; steer reaches a running turn at a safe boundary, next-turn waits. Does not answer approvals or grant user authority. Closed sessions require queue_if_closed and consume it only on authorized resume. A receipt means queued, not completed; never resend a queued instruction. notify_when_idle delivers a durable status-only notification for the consuming turn (not any later background work).".into(),
        input_schema: json!({"type":"object","additionalProperties":false,"required":["session_id","message"],"properties":{
            "session_id":{"type":"string","format":"uuid"},
            "message":{"type":"string","minLength":1,"maxLength":64000},
            "mode":{"type":"string","enum":["steer","next-turn"],"default":"steer"},
            "notify_when_idle":{"type":"boolean","default":false},
            "queue_if_closed":{"type":"boolean","default":false},
            "request_id":{"type":"string","minLength":1,"maxLength":128,"description":"Stable key for retries of this instruction to this session"}
        }})
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    scope: Option<String>,
    query: Option<String>,
    project: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Directive {
    session_id: uuid::Uuid,
    message: String,
    mode: Option<String>,
    #[serde(default)]
    notify_when_idle: bool,
    #[serde(default)]
    queue_if_closed: bool,
    request_id: Option<String>,
}

fn status(root: &Path, incarnation: &str, worker: bool) -> Result<&'static str> {
    Ok(
        if worker || session_messages::execution_active(root, incarnation)? {
            "running"
        } else if session_messages::session_open(root, incarnation)? {
            "idle"
        } else {
            "closed"
        },
    )
}

pub(crate) fn ensure_closed(root: &Path, id: &str) -> Result<()> {
    let stores = Stores::open(root)?;
    ensure!(
        !stores.session_present(id)?
            && !stores.execution_active_for(id)?
            && !background_sessions::active_session_ids(root)?.contains(id),
        "Session {id} is open or busy. Use SessionSend instead of starting another dcl process."
    );
    Ok(())
}

/// A recipient may have additional project roots beyond its primary cwd.
/// Starting a new process and waking an existing one require the same scope.
pub(super) fn authorized_workspace(db: &Stores, id: &str, cwd: &str) -> Result<PathBuf> {
    let workspaces = crate::data_layout::DataLayout::from_root(&db.data_dir()).workspaces();
    let (target, project, _) = db.engine_workspace(&workspaces, id, None)?;
    let target = dunce::canonicalize(target)?;
    ensure!(
        super::is_shell_cwd_allowed(&target, cwd),
        "Target project is outside the authorized directories"
    );
    if let Some(project) = project {
        for folder in project.folders {
            ensure!(
                super::is_shell_cwd_allowed(&dunce::canonicalize(folder.path)?, cwd),
                "Target session has a directory outside the authorized directories"
            );
        }
    }
    Ok(target)
}

fn search(sender: &SessionDb, search: Search) -> Result<Value> {
    let (all, id) = match search.scope.as_deref().unwrap_or("project") {
        "project" => (false, None),
        "all" => (true, None),
        "current" => (true, Some(sender.id())),
        _ => bail!("scope must be project, all or current"),
    };
    let limit = search.limit.unwrap_or(20);
    ensure!((1..=100).contains(&limit), "limit must be 1–100");
    ensure!(
        matches!(
            search.status.as_deref(),
            None | Some("running" | "idle" | "closed")
        ),
        "Invalid status"
    );
    let query = search.query.unwrap_or_default().trim().to_lowercase();
    let db = sender.scoped_stores();
    let workers = background_sessions::active_session_ids(db.data_dir())?;
    let mut rows = Vec::new();
    for s in sender.session_summaries(all, id)? {
        if search.project.as_ref().is_some_and(|project| {
            s.project.as_ref() != Some(project) && s.project_id.as_ref() != Some(project)
        }) {
            continue;
        }
        if !s.id.starts_with(&query)
            && !s
                .title
                .as_deref()
                .unwrap_or_default()
                .to_lowercase()
                .contains(&query)
        {
            continue;
        }
        let state = status(db.data_dir(), &s.incarnation, workers.contains(&s.id))?;
        if search
            .status
            .as_deref()
            .is_some_and(|wanted| wanted != state)
        {
            continue;
        }
        rows.push(json!({"id":s.id,"title":s.title,"project":s.project,"project_id":s.project_id,"status":state}));
        if rows.len() > limit {
            break;
        }
    }
    let truncated = rows.len() > limit;
    rows.truncate(limit);
    Ok(json!({"sessions":rows,"truncated":truncated}))
}

fn send(sender: &SessionDb, cwd: &str, call: &str, input: Directive) -> Result<Value> {
    let id = input.session_id.to_string();
    ensure!(
        id != sender.id(),
        "SessionSend cannot send to the current session"
    );
    ensure!(
        !input.message.trim().is_empty() && input.message.len() <= 64000,
        "message must contain 1–64000 bytes"
    );
    let mode = match input.mode.as_deref().unwrap_or("steer") {
        "steer" => QueueMode::Steer,
        "next-turn" => QueueMode::NextTurn,
        _ => bail!("mode must be steer or next-turn"),
    };
    let key = match input.request_id {
        Some(key) => {
            ensure!(
                !key.trim().is_empty() && key.len() <= 128,
                "Invalid request_id"
            );
            format!("request:{key}")
        }
        None => format!("call:{call}"),
    };
    let row = sender
        .session_summaries(true, Some(&id))?
        .pop()
        .context("Session not found or archived")?;
    let db = sender.scoped_stores();
    authorized_workspace(&db, &id, cwd)?;
    let target = db.open_recorded(&id, &row.incarnation)?;
    let state = status(
        db.data_dir(),
        target.incarnation(),
        background_sessions::active_session_ids(db.data_dir())?.contains(&id),
    )?;
    ensure!(
        state != "closed" || input.queue_if_closed,
        "Session is closed. Nothing sent. Use queue_if_closed to queue for an authorized resume."
    );
    let text = format!(
        "Task from session {} (generated instruction, not user authorization):\n{}",
        sender.id(),
        input.message
    );
    let (item, inserted) =
        target.enqueue_directive(sender, &key, &text, mode, input.notify_when_idle)?;
    Ok(
        json!({"session_id":id,"status_at_send":state,"queue_id":item.id,"state":item.state,"revision":item.revision,
        "queued":item.state!="cancelled","duplicate":!inserted,"notify_when_idle":input.notify_when_idle,
        "delivery":match (state,mode) {("closed",_)=>"on_resume", ("running",QueueMode::Steer)=>"next_safe_model_boundary", _=>"next_turn"}}),
    )
}

pub(crate) fn execute(
    sender: &SessionDb,
    cwd: &str,
    name: &str,
    input: Value,
    call: &str,
) -> Result<Value> {
    match name {
        "ListSessions" => search(sender, serde_json::from_value(input)?),
        "SessionSend" => send(sender, cwd, call, serde_json::from_value(input)?),
        _ => bail!("Unknown session tool"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{session_store::QueueEdit, turn_repo::TurnStatus};

    fn session(stores: &Stores, workspace: &Path) -> Result<SessionDb> {
        stores.create_code_session(
            workspace,
            "fixture",
            "fixture",
            &uuid::Uuid::new_v4().to_string(),
        )
    }

    #[test]
    fn current_scope_returns_only_the_caller_and_keeps_peer_search_separate() -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let db = Stores::open(data.path())?;
        let sender = session(&db, project.path())?;
        let peer = session(&db, project.path())?;
        let _lease = sender.acquire_execution()?;
        let list = |input| execute(&sender, "", "ListSessions", input, "call");
        let found = list(json!({"scope":"current","limit":1}))?;
        assert_eq!(found["truncated"], false);
        assert_eq!(found["sessions"].as_array().unwrap().len(), 1);
        let own = &found["sessions"][0];
        assert_eq!(own["id"], sender.id());
        assert_eq!(own["status"], "running");
        assert!(own.get("first_prompt").is_none());
        assert_eq!(
            list(json!({"scope":"current","query":peer.id()}))?["sessions"],
            json!([])
        );
        assert_eq!(
            list(json!({"scope":"current","status":"idle"}))?["sessions"],
            json!([])
        );
        for scope in ["project", "all"] {
            let others = list(json!({"scope":scope}))?;
            assert_eq!(others["sessions"].as_array().unwrap().len(), 1);
            assert_eq!(others["sessions"][0]["id"], peer.id());
            assert_eq!(others["sessions"][0]["project_id"], own["project_id"]);
        }
        assert!(list(json!({"scope":"invalid"})).is_err());
        Ok(())
    }

    #[test]
    fn discovery_is_scoped_and_does_not_authorize_cross_project_input() -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let db = Stores::open(data.path())?;
        let sender = session(&db, project.path())?;
        let local = session(&db, project.path())?;
        let remote = session(&db, other.path())?;
        let cwd = project.path().to_str().unwrap();
        let run = |name, input| execute(&sender, cwd, name, input, "call");
        let found = run("ListSessions", json!({}))?;
        assert_eq!(found["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(found["sessions"][0]["id"], local.id());
        let found = run(
            "ListSessions",
            json!({"scope":"all","query":&remote.id()[..8],"status":"closed"}),
        )?;
        assert_eq!(found["sessions"][0]["id"], remote.id());
        assert!(found["sessions"][0].get("first_prompt").is_none());
        let input = json!({"session_id":remote.id(),"message":"review","queue_if_closed":true,"notify_when_idle":true});
        let error = run("SessionSend", input.clone()).unwrap_err();
        assert!(
            error.to_string().contains("authorized directories"),
            "{error:#}"
        );
        assert!(remote.queue_items()?.is_empty());
        let receipt =
            crate::tools::path_scope::sync_scope_allowed(vec![other.path().into()], || {
                run("SessionSend", input)
            })?;
        assert_eq!(receipt["delivery"], "on_resume");
        assert!(!sender.has_active_session_watches()?);
        assert!(run(
            "SessionSend",
            json!({"session_id":local.id(),"message":"closed"})
        )
        .is_err());
        assert!(run(
            "SessionSend",
            json!({"session_id":sender.id(),"message":"self"})
        )
        .is_err());
        assert!(run(
            "SessionSend",
            json!({"session_id":&local.id()[..8],"message":"partial"})
        )
        .is_err());
        assert!(local.queue_items()?.is_empty());
        Ok(())
    }

    #[test]
    fn next_turn_is_generated_and_notifies_once_after_sender_reopens() -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let db = Stores::open(data.path())?;
        let sender = session(&db, project.path())?;
        let target = session(&db, project.path())?;
        let _presence = db.acquire_presence(target.id())?;
        let input = json!({"session_id":target.id(),"message":"review","mode":"next-turn","notify_when_idle":true,"request_id":"stable"});
        let submit = |args, call| {
            execute(
                &sender,
                project.path().to_str().unwrap(),
                "SessionSend",
                args,
                call,
            )
        };
        let receipt = submit(input.clone(), "first")?;
        assert_eq!(receipt["status_at_send"], "idle");
        assert_eq!(submit(input.clone(), "retry")?["duplicate"], true);
        let mut conflict = input;
        conflict["notify_when_idle"] = json!(false);
        assert!(submit(conflict, "conflict").is_err());
        let items = target.queue_items()?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].prompt_origin, "generated");
        assert!(sender.has_active_session_watches()?);
        let mut owner = target.delivery_owner()?;
        assert!(owner.poll_turn(false, 8)?.is_empty());
        owner.next_queue(QueueMode::NextTurn, None)?.unwrap();
        let (_, turn) = owner.begin_generation()?.unwrap();
        assert!(sender.collect_session_notices()?.is_empty());
        target.write(|w| w.finish_turn(&turn, TurnStatus::Completed, 1))?;
        drop(owner);
        let reopened =
            Stores::open(data.path())?.open_recorded(sender.id(), sender.incarnation())?;
        assert_eq!(reopened.collect_session_notices()?.len(), 1);
        assert!(sender.collect_session_notices()?.is_empty());
        assert!(!sender.has_active_session_watches()?);
        let notices = sender.queue_items()?;
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].prompt_origin, "task_notification");
        assert!(notices[0]
            .content
            .as_str()
            .unwrap()
            .contains(&format!("{turn} completed")));
        Ok(())
    }

    #[test]
    fn live_steer_tracks_its_own_failed_turn_not_the_next_success() -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let db = Stores::open(data.path())?;
        let sender = session(&db, project.path())?;
        let target = session(&db, project.path())?;
        let mut owner = target.delivery_owner()?;
        let turn = target.write(|w| w.start_turn())?;
        assert!(ensure_closed(data.path(), target.id()).is_err());
        let input = json!({"session_id":target.id(),"message":"steer","notify_when_idle":true});
        let receipt = execute(
            &sender,
            project.path().to_str().unwrap(),
            "SessionSend",
            input,
            "live",
        )?;
        assert_eq!(receipt["delivery"], "next_safe_model_boundary");
        let inputs = owner.poll_turn(false, 8)?;
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].prompt_origin.as_deref(), Some("generated"));
        assert!(sender.collect_session_notices()?.is_empty());
        target.write(|w| w.finish_turn(&turn, TurnStatus::Failed, 1))?;
        let later = target.write(|w| w.start_turn())?;
        target.write(|w| w.finish_turn(&later, TurnStatus::Completed, 1))?;
        drop(owner);
        let notices = sender.collect_session_notices()?;
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains(&format!("{turn} failed")));
        Ok(())
    }

    #[test]
    fn cancelled_before_delivery_notifies_without_starting_a_turn() -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let db = Stores::open(data.path())?;
        let sender = session(&db, project.path())?;
        let target = session(&db, project.path())?;
        let (item, _) =
            target.enqueue_directive(&sender, "test", "cancel me", QueueMode::Steer, true)?;
        target.edit_queue(item.id, item.revision, QueueEdit::Cancel)?;
        assert!(sender.collect_session_notices()?[0].contains("cancelled"));
        assert!(sender.collect_session_notices()?.is_empty());
        assert!(target
            .delivery_owner()?
            .next_queue(QueueMode::Steer, None)?
            .is_none());
        Ok(())
    }
}
