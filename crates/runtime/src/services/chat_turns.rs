//! One turn of a session driven from an IM chat, shared by `dcl im run`,
//! Desktop and the server: admission, the saved transcript, and the work that
//! finished in the background between turns.
use crate::db::message_repo::{ToolCallRow, ToolTiming};
use crate::db::session_store::{ExecutorHistory, SegmentPlacement, SegmentUpdate, Stores};
use crate::db::turn_repo::TurnStatus;
use crate::native_engine::provider_manager::ApiFormat;
use crate::native_engine::tool_loop::EngineEvent;
use crate::services::input_queue::QueueOrigin;
use crate::services::session_messages::ExecutionLease;
use anyhow::Result;
use deepseek_code_im::agent_port::{AgentTurnEvent, BackgroundWork, PromptInput, PromptMode};
use deepseek_code_im::channel::AttachmentKind;
use deepseek_code_im::i18n::t;
use futures::stream::BoxStream;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

const TASK_NOTIFICATION: &str = "task_notification";

/// A turn that owns its session and whose user message is saved.
pub struct ChatTurn {
    pub lease: Arc<ExecutionLease>,
    pub assistant_id: String,
    pub messages: Vec<Value>,
    pub context_boundary: Option<String>,
    turn_id: String,
    audio_files: Vec<String>,
    audio_unavailable: bool,
}

/// Use the normal history and provider projection, including vision/OCR and
/// native audio or the configured transcription fallback. Always keep paths:
/// binary blocks can be omitted when the format or model budget requires it.
pub async fn admit_input(
    db: &Arc<Stores>,
    session: &str,
    input: &PromptInput,
    api_format: ApiFormat,
) -> Result<Option<ChatTurn>> {
    let mut display = String::new();
    if let Some(q) = &input.quote_text {
        display.push_str(&format!("> {}{q}\n\n", t("Quote: ", "引用：")));
    }
    display.push_str(input.text.trim());
    let mut blocks = Vec::new();
    let mut audio_files = Vec::new();
    let mut audio_unavailable = false;
    if !input.attachments.is_empty() {
        if !display.is_empty() {
            display.push_str("\n\n");
        }
        display.push_str(t("[Attachments]\n", "[用户发送的附件]\n"));
        // Allow for base64 and text in the 32 MiB normalized input limit.
        let mut budget = crate::runtime::MAX_IMAGE_BYTES;
        let inbox = db.data_dir().canonicalize().ok().map(|root| {
            crate::data_layout::DataLayout::from_root(&root)
                .tool_outputs()
                .join("im-inbound")
        });
        for file in &input.attachments {
            display.push_str(&format!(
                "- {} ({:?}): {}\n",
                file.filename,
                file.kind,
                file.path.display()
            ));
            // Do not open arbitrary paths supplied by another IM adapter.
            let path = &file.path;
            if inbox.is_none()
                || path.parent() != inbox.as_deref()
                || path.canonicalize().as_ref().ok() != Some(path)
            {
                continue;
            }
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if !meta.is_file() || !crate::runtime::account_allows(path) {
                continue;
            }
            // A generic document may actually be a photo or audio file. Never
            // send a document to the audio decoder solely on its claimed type.
            let mime = crate::media::sniff_file(path).unwrap_or_default();
            let audio = mime.starts_with("audio/")
                || (file.kind == AttachmentKind::Audio
                    && matches!(mime, "video/mp4" | "video/webm"));
            let block = match mime {
                m if m.starts_with("image/") && meta.len() <= budget => {
                    let path = path.clone();
                    let image = tokio::task::spawn_blocking(move || {
                        crate::runtime::image_block_from_file(&path)
                    })
                    .await
                    .ok()
                    .and_then(Result::ok);
                    if image.is_some() {
                        budget -= meta.len();
                    }
                    image
                }
                _ if audio && file.transcript.is_none() => crate::media::from_path(path).await.ok(),
                _ if matches!(file.kind, AttachmentKind::Image | AttachmentKind::Audio)
                    || mime.starts_with("image/") =>
                {
                    None
                }
                _ => continue,
            };
            if let Some(block) = block {
                if audio {
                    if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                        audio_files.push(name.to_owned());
                    }
                }
                blocks.push(block);
            } else {
                audio_unavailable |= file.kind == AttachmentKind::Audio || audio;
                display.push_str(t(
                    "  Path only; unsupported format or input limit.\n",
                    "  仅提供路径，格式不支持或超出输入限制。\n",
                ));
            }
        }
    }
    let waiting = input.mode == PromptMode::Waiting;
    let (db, session) = (db.clone(), session.to_owned());
    tokio::task::spawn_blocking(move || {
        if waiting {
            return admit(&db, &session, None, &api_format);
        }
        let content = if blocks.is_empty() {
            None
        } else {
            blocks.insert(0, serde_json::json!({"type":"text", "text":display}));
            crate::runtime::normalize_user_content(&Value::Array(blocks)).ok()
        };
        let mut turn = admit_content(&db, &session, Some(&display), content.as_ref(), &api_format)?;
        if let Some(turn) = turn.as_mut() {
            turn.audio_unavailable = audio_unavailable || (content.is_none() && !audio_files.is_empty());
            turn.audio_files = audio_files;
            if turn.messages.is_empty() {
                turn.messages.push(serde_json::json!({"role":"user", "content": content.unwrap_or(Value::String(display))}));
            }
        }
        Ok(turn)
    })
    .await?
}

/// Starts a turn for `text`, or for the background result that waits first in
/// the session's queue when there is no text. `None` means nothing waits.
pub fn admit(
    db: &Arc<Stores>,
    session: &str,
    text: Option<&str>,
    api_format: &ApiFormat,
) -> Result<Option<ChatTurn>> {
    admit_content(db, session, text, None, api_format)
}

fn admit_content(
    db: &Arc<Stores>,
    session: &str,
    text: Option<&str>,
    content: Option<&Value>,
    api_format: &ApiFormat,
) -> Result<Option<ChatTurn>> {
    let shard = db.open_session(session)?;
    let lease = Arc::new(shard.acquire_execution()?);
    let (turn_id, assistant_id) = match text {
        Some(text) => {
            shard.admit_prompt(text, content, "typed")?;
            shard.write(|w| {
                let turn_id = w.start_turn()?;
                let assistant_id = w.segment(&turn_id)?;
                Ok((turn_id, assistant_id))
            })?
        }
        None => {
            let Some(item) = db
                .next_desktop_input(session)?
                .filter(|item| item.prompt_origin == TASK_NOTIFICATION)
            else {
                return Ok(None);
            };
            let mut turn = db.start_desktop_input(session, lease.clone(), &item)?;
            let assistant_id = turn.ensure_segment()?;
            (turn.record().turn_id.clone(), assistant_id)
        }
    };
    let (messages, context_boundary) = shard.read(|r| r.model_history(api_format))?;
    Ok(Some(ChatTurn {
        lease,
        assistant_id,
        messages,
        context_boundary,
        turn_id,
        audio_files: Vec::new(),
        audio_unavailable: false,
    }))
}

/// Claims what finished in the background since the last call and queues it for
/// the model, as the terminal does while it waits for input. A terminal that
/// has the session open reports it there instead.
pub fn collect_background(db: &Arc<Stores>, session: &str) -> Result<BackgroundWork> {
    if db.session_present(session)? {
        return Ok(BackgroundWork::default());
    }
    let root = db.data_dir().to_path_buf();
    let shard = db.open_session(session)?;
    let mut notices = super::background_sessions::collect_completed(
        &crate::runtime::SessionStore::new(db.clone()),
        &root,
        session,
    )?;
    for task in crate::tools::background_shell::collect_finished(&root, session)? {
        // Whoever stopped a command already knows.
        if task.status != "cancelled" {
            shard.enqueue_cli_input(QueueOrigin::TaskNotification, &task.notification())?;
        }
        notices.push(format!("● {}", task.summary()));
    }
    for event in crate::tools::monitor::collect_events(&root, session)? {
        shard.enqueue_cli_input(QueueOrigin::TaskNotification, &event.notification())?;
        notices.push(format!("● {}", event.summary()));
    }
    let waiting = db
        .next_desktop_input(session)?
        .is_some_and(|item| item.prompt_origin == TASK_NOTIFICATION);
    Ok(BackgroundWork { notices, waiting })
}

/// The assistant segment being written.
#[derive(Clone, Default)]
struct Segment {
    id: String,
    text: String,
    thinking: String,
    tools: Vec<ToolCallRow>,
    durations: HashMap<String, ToolTiming>,
    snapshots: Vec<Value>,
}

/// How a save ends the segment, if it does.
enum Save {
    /// The turn goes on; the engine may still change this segment.
    Live,
    /// Another segment follows, after this context boundary if there is one.
    Sealed(Option<String>),
    Finished(TurnStatus, u64),
}

struct Transcript {
    db: Arc<Stores>,
    session: String,
    turn_id: String,
    segment: Segment,
}

impl Transcript {
    async fn save(&self, save: Save) {
        let (db, session, turn) = (
            self.db.clone(),
            self.session.clone(),
            self.turn_id.clone(),
        );
        let segment = self.segment.clone();
        let saved = tokio::task::spawn_blocking(move || -> Result<()> {
            let shard = db.open_session(&session)?;
            let snapshots =
                (!segment.snapshots.is_empty()).then(|| Value::Array(segment.snapshots));
            let before = match &save {
                Save::Sealed(Some(boundary)) => SegmentPlacement::Before(boundary),
                _ => SegmentPlacement::Current,
            };
            let update = SegmentUpdate {
                placement: before,
                text: Some(&segment.text),
                thinking: (!segment.thinking.is_empty()).then_some(segment.thinking.as_str()),
                tools: &segment.tools,
                durations: Some(&segment.durations),
                snapshots: snapshots.as_ref(),
                ..Default::default()
            };
            let history = ExecutorHistory::Session(shard.clone());
            let saved = if matches!(save, Save::Live) {
                history.save_live_segment(&segment.id, update)
            } else {
                history.save_segment(&segment.id, update)
            };
            // The turn ends even when its last segment could not be saved.
            if let Save::Finished(status, elapsed_ms) = save {
                shard.write(|w| w.finish_turn(&turn, status, elapsed_ms))?;
            }
            saved
        })
        .await;
        if let Ok(Err(error)) = saved {
            tracing::error!(module = "IM", "Failed to save the turn: {error:#}");
        }
    }

    /// Seals the segment and continues in the one the engine reserved.
    async fn roll_over(&mut self, boundary: Option<String>, next: Option<String>) {
        self.save(Save::Sealed(boundary)).await;
        if let Some(id) = next {
            self.segment = Segment {
                id,
                ..Default::default()
            };
        }
    }
}

/// Saves the turn while it runs and passes on what the chat shows.
/// `service` is the standalone `dcl im run`: it logs tools to its terminal and
/// can restart itself.
pub fn stream(
    db: Arc<Stores>,
    session: String,
    turn: ChatTurn,
    mut events: mpsc::Receiver<EngineEvent>,
    pending_tools: Arc<Mutex<HashMap<String, String>>>,
    service: bool,
) -> BoxStream<'static, AgentTurnEvent> {
    let started = std::time::Instant::now();
    Box::pin(async_stream::stream! {
        // Released with the stream, before the next turn of the session starts.
        let _lease = turn.lease;
        let mut transcript = Transcript {
            db: db.clone(),
            session: session.clone(),
            turn_id: turn.turn_id,
            segment: Segment { id: turn.assistant_id, ..Default::default() },
        };
        // Reply text of the segments sealed so far.
        let mut earlier = String::new();
        let mut audio_unavailable = turn.audio_unavailable;
        let mut separate_thinking = false;
        let elapsed = || started.elapsed().as_millis() as u64;
        while let Some(event) = events.recv().await {
            match event {
                EngineEvent::MessageStart { model } => {
                    separate_thinking = true;
                    yield AgentTurnEvent::TurnStarted { model };
                }
                EngineEvent::Text(delta) => {
                    transcript.segment.text.push_str(&delta);
                    yield AgentTurnEvent::TextDelta(delta);
                }
                EngineEvent::Thinking(delta) => {
                    let thinking = &mut transcript.segment.thinking;
                    if !delta.is_empty() {
                        if std::mem::take(&mut separate_thinking)
                            && !thinking.is_empty()
                            && !thinking.ends_with('\n')
                        {
                            thinking.push_str("\n\n");
                        }
                        thinking.push_str(&delta);
                    }
                    yield AgentTurnEvent::ThinkingDelta(delta);
                }
                EngineEvent::RequestSnapshot(snapshot) => {
                    let snapshots = &mut transcript.segment.snapshots;
                    match snapshots.iter_mut().find(|s| s["id"] == snapshot["id"]) {
                        Some(old) => *old = snapshot,
                        None => snapshots.push(snapshot),
                    }
                    transcript.save(Save::Live).await;
                }
                EngineEvent::ToolUseStart { tool_use_id, tool_name, tool_input, display_title, .. } => {
                    if service {
                        let detail: String = ["command", "file_path", "path"]
                            .iter()
                            .find_map(|key| tool_input[*key].as_str())
                            .map(|text| text.chars().take(100).collect())
                            .unwrap_or_default();
                        let detail = if detail.is_empty() { detail } else { format!(" ({detail})") };
                        println!("[IM Tool Start] session={session} tool={tool_name}{detail}");
                    }
                    let input = serde_json::to_string(&tool_input).ok();
                    let segment = &mut transcript.segment;
                    match segment.tools.iter_mut().find(|tool| tool.id == tool_use_id) {
                        Some(existing) => existing.input = input,
                        None => segment.tools.push(ToolCallRow {
                            id: tool_use_id.clone(),
                            message_id: segment.id.clone(),
                            name: tool_name.clone(),
                            input,
                            output: None,
                            is_error: false,
                            sort_order: segment.tools.len() as i64,
                        }),
                    }
                    transcript.save(Save::Live).await;
                    yield AgentTurnEvent::ToolStarted { tool_use_id, tool_name, display_title };
                }
                EngineEvent::ToolBodyDuration { tool_use_id, started_at_ms, duration_ms } => {
                    transcript.segment.durations.insert(
                        tool_use_id,
                        ToolTiming { started_at_ms: Some(started_at_ms), duration_ms },
                    );
                }
                EngineEvent::ToolUseDone { tool_use_id, tool_name, output, is_error, .. } => {
                    if service {
                        println!("[IM Tool Done]  session={session} tool={tool_name} is_error={is_error}");
                    }
                    if let Some(tool) = transcript.segment.tools.iter_mut().find(|tool| tool.id == tool_use_id) {
                        tool.output = Some(output);
                        tool.is_error = is_error;
                    }
                    transcript.save(Save::Live).await;
                    yield AgentTurnEvent::ToolFinished { tool_use_id, tool_name, is_error };
                }
                EngineEvent::ContextReset { session_id, boundary_id, assistant_id, .. } if session_id == session => {
                    keep_reply(&mut earlier, &transcript.segment.text);
                    transcript.roll_over(Some(boundary_id), assistant_id).await;
                    separate_thinking = false;
                }
                EngineEvent::SegmentRollover { session_id, assistant_id } if session_id == session => {
                    keep_reply(&mut earlier, &transcript.segment.text);
                    transcript.roll_over(None, assistant_id).await;
                    separate_thinking = false;
                }
                EngineEvent::ToolPermission { request_id, tool_use_id, tool_name, input } => {
                    pending_tools.lock().await.insert(request_id.clone(), tool_use_id.clone());
                    println!("[IM Approval]   session={session} tool={tool_name} waiting for an answer");
                    yield AgentTurnEvent::ApprovalRequested { request_id, tool_use_id, tool_name, input };
                }
                EngineEvent::AskUser { request_id, tool_use_id, question, options, tool_input } => {
                    pending_tools.lock().await.insert(request_id.clone(), tool_use_id.clone());
                    yield AgentTurnEvent::question_requested(request_id, tool_use_id, question, options, &tool_input);
                }
                EngineEvent::MediaNotice(line) => {
                    // Ignore notices for older media replayed with this turn.
                    // Never forward raw decoder output, paths or progress to IM.
                    if let Some((name, _)) = line.split_once(": ") {
                        audio_unavailable |= turn.audio_files.iter().any(|file| file == name);
                    }
                }
                EngineEvent::MessageStop { full_text, stop_reason } => {
                    if !full_text.trim().is_empty() {
                        transcript.segment.text = full_text.clone();
                    }
                    let status = if stop_reason.as_deref() == Some("cancelled") {
                        TurnStatus::Cancelled
                    } else {
                        TurnStatus::Completed
                    };
                    transcript.save(Save::Finished(status, elapsed())).await;
                    if service {
                        if let Some((auto_continue, reason)) = restart_request(&db, &session).await {
                            yield AgentTurnEvent::RestartRequested { auto_continue, reason };
                        }
                    }
                    keep_reply(&mut earlier, &full_text);
                    if audio_unavailable {
                        keep_reply(&mut earlier, t(
                            "Audio was saved but could not be sent or transcribed. Check the format, model audio support or dcl voice-config.",
                            "有音频已保存，但未能交给模型或转写。请检查文件格式、模型音频能力或 dcl voice-config。",
                        ));
                    }
                    yield AgentTurnEvent::TurnCompleted { full_text: earlier, stop_reason };
                    return;
                }
                EngineEvent::Error(error) => {
                    transcript.save(Save::Finished(TurnStatus::Failed, elapsed())).await;
                    yield AgentTurnEvent::TurnFailed { error };
                    return;
                }
                _ => {}
            }
        }
        transcript.save(Save::Finished(TurnStatus::Cancelled, elapsed())).await;
    })
}

fn keep_reply(reply: &mut String, text: &str) {
    if !reply.is_empty() && !text.trim().is_empty() {
        reply.push_str("\n\n");
    }
    reply.push_str(text);
}

async fn restart_request(db: &Arc<Stores>, session: &str) -> Option<(bool, Option<String>)> {
    use super::restart_requests::{take, Request};
    let (db, session) = (db.clone(), session.to_owned());
    let request = tokio::task::spawn_blocking(move || take(&db, &session))
        .await
        .ok()?
        .ok()??;
    let (auto_continue, reason) = match request {
        Request::Wait(reason) => (false, reason),
        Request::Continue { reason, .. } => (true, reason),
    };
    Some((auto_continue, (!reason.is_empty()).then_some(reason)))
}

#[cfg(test)]
#[path = "chat_turns_tests.rs"]
mod tests;
