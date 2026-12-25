use super::*;

pub(super) fn is_turn_cancel_error(error: &anyhow::Error) -> bool {
    is_turn_cancellation(&error.to_string())
        || error.downcast_ref::<io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::ConnectionReset
            )
        })
}

pub(super) fn is_turn_cancellation(error: &str) -> bool {
    error.starts_with("Interrupted")
        || error.starts_with("Autocompact interrupted;")
        || error.starts_with("Autocompact task cancelled;")
        || error.starts_with("Background task cancelled")
        || error.starts_with("Tool permission interrupted")
        || error.starts_with("Turn stopped: cancelled")
        || error.starts_with("Turn stopped: interrupted")
        || error == "Live terminal input closed"
        || error == "Terminal answer cancelled"
        || error == "Input closed"
}

/// An AskUserQuestion question as terminal text: the header, then numbered
/// options with their descriptions and previews shown in full, since the
/// terminal prompt has no per-option focus to reveal them on.
pub(super) fn question_prompt(question: &str, options: &[String], input: &Value) -> String {
    let mut prompt = match input["header"]
        .as_str()
        .filter(|header| !header.trim().is_empty())
    {
        Some(header) => format!("[{header}] {question}"),
        None => question.to_owned(),
    };
    let details = input["options"].as_array();
    for (index, option) in options.iter().enumerate() {
        prompt.push_str(&format!("\n{}. {option}", index + 1));
        let detail = details.and_then(|details| details.get(index));
        if let Some(description) = detail
            .and_then(|d| d["description"].as_str())
            .filter(|d| !d.trim().is_empty())
        {
            prompt.push_str(&format!(" \u{2014} {description}"));
        }
        if let Some(preview) = detail
            .and_then(|d| d["preview"].as_str())
            .filter(|p| !p.trim().is_empty())
        {
            for line in preview.lines() {
                prompt.push_str(&format!("\n     \u{2502} {line}"));
            }
        }
    }
    if input["multiSelect"] == true {
        prompt.push_str(
            "\n(Choose one or more: numbers separated by commas, or type your own answer.)",
        );
    }
    prompt
}

/// Numbers become option labels; several are allowed for multiSelect.
/// Anything else is the user's own answer.
pub(super) fn chosen_options(answer: &str, options: &[String], multi: bool) -> String {
    let picks: Option<Vec<&String>> = answer
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<usize>()
                .ok()
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| options.get(i))
        })
        .collect();
    match picks {
        Some(picks) if !picks.is_empty() && (multi || picks.len() == 1) => picks
            .iter()
            .map(|pick| pick.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        _ => answer.to_owned(),
    }
}

pub(super) async fn turn_answer(
    session: &Session,
    progress: &mut crate::terminal::live::TurnDisplay,
    input: &mut Option<TerminalInput>,
    question: String,
) -> Result<String> {
    if let Some(live) = progress.live.as_ref() {
        let answer = live.question(question);
        return wait_answer(session, progress, input, answer).await;
    }
    progress.clear();
    let reader = input.as_mut().context(
        "No interactive user is attached; state your assumption and continue or stop before an irreversible action",
    )?;
    eprintln!("\n{question}");
    read_answer(reader).await
}

/// Waits for a live question's reply while handling mode cycling, queued
/// prompts and cancellation.
pub(super) async fn wait_answer(
    session: &Session,
    progress: &mut crate::terminal::live::TurnDisplay,
    input: &mut Option<TerminalInput>,
    mut answer: tokio::sync::oneshot::Receiver<String>,
) -> Result<String> {
    // Captured before the first poll: this loop handles actions and renders
    // before waiting again, and a signal in that gap must not be lost.
    let mut interrupt = crate::signals::interrupt_scope();
    {
        loop {
            tokio::select! {
                response=&mut answer=>return response.context("Terminal answer cancelled"),
                action=progress.action()=>match action {
                    Some(crate::terminal::live::Action::CyclePermission) => {
                        match session.cycle_permission_mode().await {
                            Ok(mode) => progress.set_permission_mode(mode),
                            Err(error) => progress.notice(&format!("Permission mode: {error:#}")),
                        }
                    },
                    Some(crate::terminal::live::Action::Cancel)|None=>bail!("Interrupted"),
                    Some(crate::terminal::live::Action::Resume(_))=>progress.notice("Answer the pending question before switching sessions."),
                    Some(crate::terminal::live::Action::Detach)=>progress.notice("Answer the pending question before detaching."),
                    Some(crate::terminal::live::Action::GoalDecision { .. })=>progress.notice("Answer the pending question first."),
                    Some(crate::terminal::live::Action::McpMenu(_)|crate::terminal::live::Action::EditQueued|crate::terminal::live::Action::BackgroundShell(_)|crate::terminal::live::Action::SendNow)=>{},
                    Some(crate::terminal::live::Action::Submit(prompt) | crate::terminal::live::Action::Queue(prompt))=>if let Some(reader)=input.as_mut(){reader.queue_prompt(prompt);},
                    Some(crate::terminal::live::Action::SideQuestion(question))=>if let Some(reader)=input.as_mut(){reader.queue_prompt(format!("/btw {question}"));},
                    Some(crate::terminal::live::Action::Draft(draft))=>if let Some(reader)=input.as_ref(){reader.restore_draft(draft);},
                },
                _=interrupt.interrupted()=>bail!("Interrupted"),
            }
        }
    }
}

pub(super) async fn read_answer(reader: &mut TerminalInput) -> Result<String> {
    tokio::select! { answer = reader.read_answer("") => answer?.context("Input closed"), _ = crate::signals::interrupted() => bail!("Interrupted") }
}

pub(crate) fn emit_json(value: &Value) -> Result<()> {
    if deepseek_code_core::services::session_worker::emit_event(value)? {
        return Ok(());
    }
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, value)?;
    writeln!(stdout)?;
    stdout.flush()?;
    Ok(())
}

/// `# text` on one line saves a memory note. Pasted Markdown that opens with a
/// heading has more lines and is an ordinary prompt.
pub(crate) fn is_memory_note(prompt: &str) -> bool {
    prompt.trim_start().starts_with("# ") && !prompt.contains(['\n', '\r'])
}

/// Plain text typed during a turn goes to the model at its next tool
/// boundary; commands, shell and memory input wait for the turn to end.
pub(crate) fn queues_mid_turn(prompt: &str) -> bool {
    let text = prompt.trim_start();
    !text.is_empty() && !text.starts_with('/') && !text.starts_with('!') && !is_memory_note(prompt)
}
