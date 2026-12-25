use super::*;

pub(super) fn run(
    state: &mut State,
    screen: &mut Frame,
    updates: &mpsc::Receiver<Update>,
    actions: &async_mpsc::UnboundedSender<Action>,
    on_cancel: Option<&(dyn Fn(&'static str) + Send)>,
) -> io::Result<()> {
    let cancel = |cause| {
        if let Some(publish) = on_cancel {
            publish(cause);
        }
        let _ = actions.send(Action::Cancel);
    };
    let _alternate_cleanup = AlternateCleanup;
    let mut selection = crate::terminal::mouse_selection::Selection::default();
    let mut last_tick = Instant::now();
    let mut last_agents = Instant::now() - Duration::from_secs(1);
    // A stale footer poll can arrive between the handoff snapshot and Stop.
    let mut closing_shells = None;
    let mut cancelled_handoff = false;
    let mut subagents: Option<crate::terminal::subagents::Panel> = None;
    let mut agent_context = None;
    let mut agent_preview = String::new();
    let mut copy_click = crate::terminal::mouse_selection::CopyClick::default();
    let mut copy_feedback_at: Option<Instant> = None;
    let mut selection_copy: Option<(usize, bool)> = None;
    let mut selection_copy_at: Option<Instant> = None;
    let mut badge = crate::terminal::corner_badge::CornerBadge::default();
    let mut drag_mouse = None;
    let mut last_drag = Instant::now();
    let mut input_reader = crate::terminal::paste_input::Reader::new()?;
    screen.draw(state)?;
    loop {
        let mut dirty = false;
        if state.copy_feedback.is_some()
            && copy_feedback_at.is_some_and(|at| at.elapsed() >= Duration::from_secs(2))
        {
            state.copy_feedback = None;
            copy_feedback_at = None;
            dirty = true;
        }
        if selection_copy.is_some()
            && selection_copy_at.is_some_and(|at| at.elapsed() >= Duration::from_secs(2))
        {
            selection_copy = None;
            selection_copy_at = None;
        }
        while !selection.retained() {
            let update = updates.try_recv();
            // Anything that can add a row comes after the text sent before it.
            if !matches!(&update, Err(mpsc::TryRecvError::Empty)
                | Ok(Update::Text(_) | Update::Thinking(..) | Update::Activity(_) | Update::ContextUsage(_)))
            {
                for piece in state.pacer.take_all() {
                    show_piece(state, screen, piece)?;
                    dirty = true;
                }
            }
            match update {
                Ok(Update::Copy(number, command, body)) => {
                    screen.scrollback.bind_tool_copy(number, command, body)
                }
                Ok(Update::PanelClient(client)) => state.panel_client = Some(client),
                Ok(Update::GoalProposal(proposal)) => {
                    if let Some((id, condition)) = &proposal {
                        if state.goal_proposal.as_ref().is_none_or(|old| old.0 != *id) {
                            screen.log(&format!("Proposed session goal:\n{}\nCtrl+Y approves this condition; Ctrl+N declines. The current task continues.", terminal_text(condition)))?;
                        }
                    }
                    state.goal_proposal = proposal;
                    dirty = true;
                },
                Ok(Update::PermissionMode(mode)) => { state.mode = mode; dirty = true; },
                Ok(Update::Text(text)) => state.pacer.push(pacer::Piece::Text(text), Instant::now()),
                Ok(Update::Notice(text)) => {
                    if text.starts_with("● Model handoff completed") {
                        cancelled_handoff = false;
                    }
                    finish_text(state, screen);
                    screen.separate_block();
                    screen.log(&text)?;
                    dirty = true;
                }
                Ok(Update::Inspection(command, text)) => {
                    if command.trim() == "/copy-session-id" {
                        // Feedback occupies the existing footer, so copying
                        // never moves the running tool or allocates notice rows.
                        state.copy_feedback = Some(text);
                        copy_feedback_at = None;
                    } else if command.trim() == "/status" || command.trim().starts_with("/tasks") {
                        if state.status_page.is_none() {
                            execute!(crate::terminal_output::stderr(), terminal::EnterAlternateScreen)?;
                        }
                        state.inspection_scroll = 0;
                        state.inspection_title = if command.trim().starts_with("/tasks") { "Tasks" } else { "Status" }.into();
                        state.status_page = Some(text);
                    } else {
                        state.notices.push(format!("{command}\n{text}"));
                    }
                    dirty = true;
                }
                Ok(Update::Styled(lines)) => {
                    finish_text(state, screen);
                    if !lines.is_empty() { screen.separate_block(); }
                    let width = crate::terminal::size().0.saturating_sub(1) as usize;
                    let color = std::env::var_os("NO_COLOR").is_none();
                    for line in lines {
                        screen.log_rendered(&change_view::render(&line, width, color));
                    }
                    dirty = true;
                }
                Ok(Update::FileSummary(lines, files)) => {
                    finish_text(state, screen);
                    screen.separate_block();
                    let width = crate::terminal::size().0.saturating_sub(1) as usize;
                    let color = std::env::var_os("NO_COLOR").is_none();
                    if let Some(header) = lines.first() {
                        screen.log_rendered(&change_view::render(header, width, color));
                    }
                    let files = std::sync::Arc::new(files);
                    for selected in 0..files.len() {
                        let (block, rows) = screen.scrollback.file(crate::terminal::file_review::Review { files: files.clone(), selected });
                        for row in rows { screen.log_line(row, Some(block)); }
                    }
                    dirty = true;
                }
                Ok(Update::Expandable(short, full)) => {
                    finish_text(state, screen);
                    screen.log_block(short, full);
                    dirty = true;
                }
                Ok(Update::ShellCommand(id, lines)) => {
                    state.shell_commands.insert(id, lines);
                    dirty = true;
                }
                Ok(Update::ToolStarted(id, header, shell)) => {
                    screen.start_call(state, id, header, shell);
                    dirty = true;
                }
                Ok(Update::BashExecution(id, execution)) => {
                    state.bash_execution(&id, execution);
                    dirty = true;
                }
                Ok(Update::BackgroundFinished(id, name, failed, short, full, task)) => {
                    state.shell_commands.remove(&id);
                    screen.completed_calls.insert(id.clone());
                    state.end_call(&id);
                    flush_notices(state, screen)?;
                    finish_text(state, screen);
                    let block = screen.finish_tool_block(&id, short, full);
                    screen.scrollback.bind_call(block, &id);
                    screen.scrollback.bind_tool(block, &name, failed);
                    if let Some((root, session)) = &state.shell_context {
                        screen.scrollback.bind_background(
                            block,
                            root.clone(),
                            session.clone(),
                            task,
                        );
                    }
                    dirty = true;
                }
                Ok(Update::Finished(id, name, failed, short, full)) => {
                    state.shell_commands.remove(&id);
                    screen.finish_call(state, &id, &name, failed, short, full)?;
                    dirty = true;
                }
                Ok(Update::ShellContext(root, session, owner, counts)) => {
                    state.background_counts = counts;
                    agent_context = owner.and_then(|owner| {
                        let paths = deepseek_code_core::runtime::RuntimePaths::new(root.clone()).ok()?;
                        let mut context = crate::services::context(&paths).ok()?;
                        context.db = std::sync::Arc::new(owner.scoped_stores());
                        Some((context, owner))
                    });
                    state.shell_context = Some((root, session));
                }
                Ok(Update::Workspace(path)) => {
                    state.workspace = path;
                    dirty = true;
                }
                Ok(Update::StatusBar(data)) => {
                    state.status_bar = Some(data);
                    dirty = true;
                }
                Ok(Update::ContextUsage(used)) => {
                    if let Some(bar) = state.status_bar.as_mut() {
                        if bar.update_context_usage(used) {
                            dirty = true;
                        }
                    }
                }
                Ok(Update::HookActivity(activity)) => {
                    if state.context_work().is_none() {
                        state.context_started = Instant::now();
                    }
                    state.hook_activity = activity;
                    dirty = true;
                }
                Ok(Update::Phase(phase)) => {
                    state.set_phase(phase);
                    dirty = true;
                }
                Ok(Update::Activity(activity)) => {
                    if state.activity != activity {
                        state.activity_started = Instant::now();
                        state.shell_expanded = false;
                    }
                    state.activity = activity;
                    dirty = true;
                }
                Ok(Update::Usage(value)) => {
                    state.usage.update(&value);
                    if value["output"].as_u64().is_some_and(|value| value > 0) {
                        state.generated_characters = 0;
                    }
                    dirty = true;
                }
                Ok(Update::Detail(id, title, body)) => {
                    state.detail(id, title, body);
                    dirty = true;
                }
                Ok(Update::Thinking(text, role)) => state.pacer.push(pacer::Piece::Thinking(text, role), Instant::now()),
                Ok(Update::Group(id, kind, label, step)) => {
                    finish_thought(state, screen);
                    if state.group.is_none() {
                        finish_answer(state, screen);
                        screen.separate_block();
                    }
                    group_call(state, id, kind, label, step);
                    dirty = true;
                }
                Ok(Update::GroupEnd) => {
                    finish_thought(state, screen);
                    finish_group(state, screen);
                    dirty = true;
                }
                Ok(Update::Transcript(lines)) => state.transcript = lines,
                Ok(Update::PinnedPrompt(text)) => { screen.pinned.text = text; dirty = true; },
                Ok(Update::Shells(count)) => closing_shells = Some(count),
                Ok(Update::Agents(count)) => state.agents = count,
                Ok(Update::AgentProgress(address, id, kind, status)) => {
                    if matches!(status.as_str(), "completed" | "failed" | "cancelled") {
                        state.foreground_agents.retain(|(key, _)| Some(key) != address.as_ref());
                    } else if let Some(address) = address.filter(|a| a.session == id && !state.foreground_agents.iter().any(|(key, _)| key == a)) {
                        state.foreground_agents.push((address, kind));
                    }
                    last_agents = Instant::now() - Duration::from_secs(1);
                    dirty = true;
                },
                Ok(Update::Todos(todos)) => {
                    if todos != state.todos {
                        state.todo_preview = Default::default();
                    }
                    state.todos = todos;
                    dirty = true;
                }
                Ok(Update::Queued(pending)) => {
                    state.queued = pending;
                    dirty = true;
                }
                Ok(Update::QueuedDelivered(text)) => {
                    finish_text(state, screen);
                    if let Some(index) = state.queued.iter().position(|queued| *queued == text) {
                        state.queued.remove(index);
                    }
                    // Task notifications are already announced and must not replace
                    // the user's pinned prompt with the internal model payload.
                    if !crate::background_commands::is_notification(&text) {
                        screen.pinned.text = text.clone();
                        screen.separate_block();
                        let (block, rows) = screen.scrollback.prompt(&text);
                        for row in rows {
                            screen.log_line(row, Some(block));
                        }
                        screen.log_rendered("");
                    }
                    dirty = true;
                }
                Ok(Update::SetDraft(text)) => {
                    state.draft.set(&text);
                    dirty = true;
                }
                Ok(Update::McpMenu(update)) => {
                    if let Some(notice) = &update.notice {
                        finish_text(state, screen);
                        screen.separate_block();
                        screen.log(notice)?;
                    }
                    if state.mcp_menu.is_none() {
                        if let Some(error) = &update.error {
                            finish_text(state, screen);
                            screen.separate_block();
                            screen.log(error)?;
                        }
                    } else if let Some(menu) = &mut state.mcp_menu {
                        menu.apply_update(update);
                    }
                    dirty = true;
                }
                Ok(Update::Choice(lines, question, options, plan_footer, reply)) => {
                    finish_text(state, screen);
                    if state.details.expanded {
                        state.details.toggle();
                    }
                    state.question(reply);
                    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: lines, question, options, selected: 0, amend: None, plan_footer, option_previews: None, checked: None });
                    dirty = true;
                }
                Ok(Update::QuestionChoice(question, options, previews, multi, reply)) => {
                    finish_text(state, screen);
                    if state.details.expanded {
                        state.details.toggle();
                    }
                    state.question(reply);
                    let checked = multi.then(|| vec![false; options.len()]);
                    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question, options, selected: 0, amend: None, plan_footer: None, option_previews: Some(previews), checked });
                    dirty = true;
                }
                Ok(Update::Question(text, reply)) => {
                    finish_text(state, screen);
                    if state.details.expanded {
                        state.details.toggle();
                    }
                    screen.log(&text)?;
                    state.question(reply);
                    dirty = true;
                }
                Ok(Update::DetachPending) => {
                    for call in std::mem::take(&mut state.running) {
                        if screen.tool_blocks.contains_key(&call.id) {
                            screen.finish_tool_block(&call.id, Vec::new(), Vec::new());
                        }
                    }
                }
                Ok(Update::Stop { error, restart_continue }) => {
                    drop(subagents.take());
                    state.agent_center_command = None;
                    state.mcp_menu = None;
                    state.task_panel = None;
                    state.inspected_shell = None;
                    if state.status_page.take().is_some() {
                        execute!(
                            crate::terminal_output::stderr(),
                            terminal::LeaveAlternateScreen
                        )?;
                    }
                    state.agent_detail = None;
                    finish_text(state, screen);
                    for notice in std::mem::take(&mut state.notices) {
                        screen.separate_block();
                        screen.log(&notice)?;
                    }
                    let draft = if state.answer.is_some() {
                        state.saved_draft_with_typeahead()
                    } else {
                        std::mem::take(&mut state.draft)
                    };
                    if !draft.characters.is_empty() {
                        let _ = actions.send(Action::Draft(draft.into_pending()));
                    }
                    for call in std::mem::take(&mut state.running) {
                        let mut header = call.header;
                        if let Some(marker) = header.0.first_mut() {
                            marker.text = change_view::FINISHED_MARKER.into();
                        }
                        screen.finish_tool_block(&call.id, vec![header.clone()], vec![header]);
                    }
                    // As in the reference CLI, after a blank line:
                    // "✻ Churned for 7m 7s · done 10:41 AM · 133.5 tok/s · cache 91%".
                    let elapsed = state.started.elapsed();
                    let mut footer = format!(
                        "\u{273b} {} for {} \u{b7} {} {}{}",
                        PAST_VERBS[state.frame.wrapping_add(elapsed.subsec_nanos() as usize) % PAST_VERBS.len()],
                        short_duration(elapsed.as_secs()),
                        error.as_deref().unwrap_or("done"),
                        chrono::Local::now().format("%-I:%M %p"),
                        state.usage.metrics_suffix(elapsed),
                    );
                    // As in the reference CLI, a turn that leaves agents running
                    // says so instead of its duration.
                    if state.agents > 0 && error.is_none() {
                        footer = format!("\u{273b} {} background agent{} running · ready for input; completion will notify", state.agents, if state.agents == 1 { "" } else { "s" });
                    }
                    // As in the reference CLI: "· 1 shell still running".
                    let shells = closing_shells.unwrap_or(state.shells);
                    if shells > 0 {
                        footer.push_str(&format!(" \u{b7} {shells} shell{} still running", if shells == 1 { "" } else { "s" }));
                    }
                    // An interrupted turn ends as in the reference CLI, inviting the
                    // next instruction instead of reporting a duration.
                    let interrupted = error.as_deref().is_some_and(|error| {
                        let error = error.to_ascii_lowercase();
                        error.contains("interrupt") || error.contains("cancelled")
                    });
                    if interrupted {
                        screen.separate_block();
                        let line = if cancelled_handoff {
                            "Model handoff cancelled · Original transcript preserved"
                        } else {
                            "Interrupted \u{b7} What should DeepSeek Code do instead?"
                        };
                        if std::env::var_os("NO_COLOR").is_some() {
                            screen.log(line)?;
                        } else {
                            screen.log_rendered(&change_view::render(&change_view::failure(line), usize::MAX, true));
                        }
                        screen.log("")?;
                        return screen.hand_off();
                    }
                    // Retain measured history even if the replacement will show a restart notice instead.
                    *crate::terminal::TURN_COMPLETION.lock().unwrap_or_else(|e| e.into_inner()) = Some(footer.clone());
                    if restart_continue {
                        return screen.hand_off();
                    }
                    screen.log("")?;
                    let width = crate::terminal::size().0.saturating_sub(1) as usize;
                    let color = std::env::var_os("NO_COLOR").is_none();
                    let footer_todos: &[(String, String)] =
                        if state.agents > 0 && error.is_none() {
                            &[]
                        } else {
                            &state.todos
                        };
                    let start = screen.scrollback.log_position();
                    for line in crate::terminal::todos::footer_items(footer_todos, width) {
                        screen.log_rendered(&change_view::render(&line, usize::MAX, color));
                    }
                    screen.scrollback.mark_todo_footer(start);
                    for line in crate::terminal::todos::footer_status(&footer, width) {
                        screen.log_rendered(&change_view::render(&line, usize::MAX, color));
                    }
                    if state.agents > 0 && error.is_none() {
                        screen.log_rendered(&change_view::render(
                            &change_view::muted("Use /subagents to switch between this session's subagents"),
                            usize::MAX,
                            std::env::var_os("NO_COLOR").is_none(),
                        ));
                    }
                    return screen.hand_off();
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        if !selection.retained() {
            for piece in state.pacer.take(Instant::now()) {
                show_piece(state, screen, piece)?;
                dirty = true;
            }
        }
        if !selection.retained() { dirty |= state.dismiss_closed_question(); }
        if let Some(message) = state.poll_task_panel() {
            screen.log(&message)?;
            dirty = true;
        }
        if let Some(command) = state.agent_center_command.take() {
            if let Some((root, session)) = &state.shell_context {
                if let Ok(context) = deepseek_code_core::runtime::RuntimePaths::new(root.clone()).and_then(|paths| crate::services::context(&paths)) {
                    screen.history_view.close()?;
                    let parent = (command == "/subagents").then(|| session.clone());
                    let mut view = crate::agent_commands::center::View::new(context, parent).map_err(io::Error::other)?;
                    view.enter()?;
                    subagents = Some(crate::terminal::subagents::Panel::Center(view));
                }
            }
        }
        if let Some(event) = input_reader.next(state.pacer.wait(Instant::now()))? {
            if state.task_panel.is_some() && state.choice.is_none() && state.answer.is_none() {
                if let Event::Key(key) = event {
                    state.task_panel_key(key);
                }
                screen.draw(state)?;
                continue;
            }
            if let Some(view) = &mut subagents {
                if view.event(&event) {
                    if let crate::terminal::subagents::Panel::Center(center) = view {
                        if let Some(target) = center.resume.take() {
                            let _ = actions.send(Action::Resume(target));
                        }
                    }
                    subagents = None;
                    screen.lines.clear();
                    screen.pending = screen.scrollback.repaint(screen.top.unwrap_or(0), screen.size.1, screen.size.0);
                    screen.draw(state)?;
                } else { view.draw()?; }
                continue;
            }
            if state.answer.is_none() && matches!(&event, Event::Key(key) if key.kind != KeyEventKind::Release && key.modifiers.contains(KeyModifiers::ALT) && matches!(key.code, KeyCode::Left | KeyCode::Right)) {
                if let Some((root, session)) = &state.shell_context {
                    if let Ok(context) = deepseek_code_core::runtime::RuntimePaths::new(root.clone()).and_then(|paths| crate::services::context(&paths)) {
                        let mut view = crate::terminal::subagents::View::new(context, session.clone());
                        if !view.event(&event) {
                            screen.history_view.close()?;
                            view.enter()?;
                            view.draw()?;
                            subagents = Some(crate::terminal::subagents::Panel::Family(view));
                        }
                    }
                }
                continue;
            }
            if crate::terminal::shortcuts::requested_in_input(&event, state.draft.characters.is_empty()) {
                selection.clear()?;
                let background = screen.covered_rows();
                crate::terminal::shortcuts::show(crate::terminal::shortcuts::Context::Running, &background, &mut || input_reader.next(Duration::from_millis(25)))?;
                screen.draw(state)?;
                continue;
            }
            if state.status_page.is_some() || state.agent_detail.is_some() {
                state.inspection_scroll = inspection_scroll(state.inspection_scroll, &event);
            }
            if state.status_page.is_some() {
                if matches!(&event, Event::Key(key) if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) || key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c'))
                {
                    state.status_page = None;
                    execute!(crate::terminal_output::stderr(), terminal::LeaveAlternateScreen)?;
                    screen.lines.clear();
                    screen.draw(state)?;
                }
                continue;
            }
            if state.agent_detail.is_some()
                && matches!(&event, Event::Key(key) if key.code == KeyCode::Esc)
            {
                state.agent_detail = None;
                screen.history_view.invalidate();
                if !screen.history_view.active() {
                    screen.pending = screen.scrollback.repaint(
                        screen.top.unwrap_or(0),
                        screen.size.1,
                        screen.size.0,
                    );
                }
                screen.lines.clear();
                screen.draw(state)?;
                continue;
            }
            if state.agent_detail.is_some()
                && matches!(&event, Event::Key(key) if matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown))
            {
                continue;
            }
            // Cancellation may arrive while waiting for a key. Never submit a
            // dismissed approval draft as a newly queued user prompt.
            if !selection.retained() && state.dismiss_closed_question() {
                screen.draw(state)?;
                continue;
            }
            match event {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if selection.retained()
                        && key.modifiers.is_empty()
                        && key.code == KeyCode::Char('c')
                    {
                        if selection.copy_retained()? {
                            if let Some((characters, copied)) = selection.take_copy_feedback() {
                                selection_copy = Some((characters, copied));
                                selection_copy_at = Some(Instant::now());
                            }
                            screen.draw(state)?;
                            continue;
                        }
                    }
                    selection.clear()?;
                    state.copy_feedback = None;
                    copy_feedback_at = None;
                    selection_copy = None;
                    selection_copy_at = None;
                    let key = match state.bindings.resolve(key, &mut state.key_pending) {
                        crate::keybindings::Resolution::Key(key) => key,
                        crate::keybindings::Resolution::Consumed => continue,
                    };
                    if key.modifiers.contains(KeyModifiers::ALT) && matches!(key.code, KeyCode::Char('>' | '<' | '.' | ',')) {
                        let command = if matches!(key.code, KeyCode::Char('>' | '.')) { "/effort +" } else { "/effort -" };
                        let _ = actions.send(Action::Submit(command.into()));
                        continue;
                    }
                    if crate::terminal::scrollback::compact_key(key) {
                        crate::terminal::scrollback::toggle_compact();
                        screen.history_view.close()?;
                        screen.draw(state)?;
                        continue;
                    }
                    if screen.history_key(state, key, &mut input_reader)? {
                        screen.draw(state)?;
                        continue;
                    }
                    if screen.history_view.active()
                        && !crate::terminal::scrollback::compact()
                        && key.code == KeyCode::Esc
                    {
                        screen.history_view.close()?;
                        screen.draw(state)?;
                        continue;
                    }
                    // With a menu open, shift+tab belongs to the menu.
                    if crate::keybindings::is_cycle_permission(key) && state.choice.is_none() {
                        state.cycle_permission(actions);
                        continue;
                    }
                    let control = key.modifiers.contains(KeyModifiers::CONTROL);
                    let before: String = state.draft.characters.iter().collect();
                    if state.choice_key(key) || state.mcp_menu_key(key, actions) || state.queue_alias_key(key, &before, actions) || state.menu_key(key) {
                    } else if control && matches!(key.code, KeyCode::Char('y' | 'n')) && state.goal_proposal.is_some() && state.answer.is_none() {
                        state.decide_goal(key.code == KeyCode::Char('y'), actions);
                    } else if crate::images::is_image_paste_key(key) && state.answer.is_none() {
                        // As at the prompt: an image on the clipboard joins the
                        // message being written as [Image #N].
                        match crate::images::paste() {
                            Some(crate::images::Pasted::Image(placeholder)) => {
                                state.undo.push(state.draft.clone());
                                state.draft.insert(&placeholder);
                            }
                            Some(crate::images::Pasted::Text(text)) => {
                                state.undo.push(state.draft.clone());
                                if let Some(warning) = state.draft.insert_paste(&text) {
                                    screen.log(&warning)?;
                                }
                            }
                            None => {}
                        }
                    } else if control && key.code == KeyCode::Char('t') {
                        state.todos_collapsed = !state.todos_collapsed;
                    } else if control && key.code == KeyCode::Char('x') {
                        state.chord = Some(Instant::now());
                        continue;
                    } else if control && key.code == KeyCode::Char('s') && state.chord.take().is_some_and(|at| at.elapsed() < Duration::from_secs(2)) {
                        let _ = actions.send(Action::SendNow);
                    } else if control && key.code == KeyCode::Char('b') {
                        if let Some(call) = state.active_command() {
                            let _ = actions.send(Action::BackgroundShell(call.id.clone()));
                        } else if !state.running.iter().any(|c| {
                            matches!(c.execution, Execution::Queued | Execution::Finishing)
                        }) {
                            let _ = actions.send(Action::Detach);
                        }
                    } else if control && key.code == KeyCode::Char('o') {
                        // As at the prompt: the transcript so far, this turn's
                        // calls included, in the full-screen pager.
                        let width = crate::terminal::size().0.saturating_sub(1) as usize;
                        let color = std::env::var_os("NO_COLOR").is_none();
                        let logged = screen.detailed_log(state, width, color);
                        let outcome = crate::terminal::transcript_pager::run_with_logged(
                            &state.transcript,
                            &logged,
                            &mut |timeout| input_reader.next(timeout),
                        )?;
                        if matches!(outcome, crate::terminal::transcript_pager::Outcome::PrintToScrollback) {
                            for row in crate::terminal::transcript_pager::printed_rows(
                                &state.transcript,
                                width,
                                color,
                            ) {
                                screen.log_rendered(&row);
                            }
                            for line in &logged {
                                screen.log_rendered(line);
                            }
                        }
                        screen.size = (0, 0);
                    } else if control && key.code == KeyCode::Char('r') && state.answer.is_none() {
                        selection.clear()?;
                        let background = screen.covered_rows();
                        let choice = crate::terminal::prompt_search::show(&background, &mut || {
                            input_reader.next(Duration::from_millis(25))
                        })?;
                        if let Some(text) = choice {
                            state.undo.push(state.draft.clone());
                            state.draft.set(&text);
                            state.history_index = state.history.len();
                        }
                        // Rows drawn under the panel are not on screen.
                        screen.size = (0, 0);
                    } else if control && key.code == KeyCode::Char('l') {
                        screen.clear()?;
                    } else if control
                        && key.code == KeyCode::Char('d')
                        && state.draft.characters.is_empty()
                    {
                        let _ = actions.send(Action::Submit("/exit".into()));
                        cancel("Ctrl+D");
                    } else if state.details.expanded
                        && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
                    {
                        state.details.scroll_by(
                            if key.code == KeyCode::PageUp {
                                -(crate::terminal::page_step(screen.panel_viewport) as isize)
                            } else {
                                crate::terminal::page_step(screen.panel_viewport) as isize
                            },
                            screen.panel_viewport,
                        );
                    } else if matches!(key.code, KeyCode::Up | KeyCode::Down)
                        && state.answer.is_none()
                        && state.draft.move_row(key.code == KeyCode::Down)
                    {
                        // Up and Down move between the rows of a multi-line draft first.
                    } else if key.code == KeyCode::Up
                        && state.answer.is_none()
                        && state.draft.characters.is_empty()
                        && !state.queued.is_empty()
                    {
                        let _ = actions.send(Action::EditQueued);
                    } else if key.code == KeyCode::Up
                        && state.answer.is_none()
                        && state.history_index > 0
                    {
                        if state.history_index == state.history.len() {
                            state.history_draft = state.draft.characters.iter().collect();
                        }
                        state.history_index -= 1;
                        state.draft.set(&state.history[state.history_index]);
                    } else if key.code == KeyCode::Down
                        && state.answer.is_none()
                        && state.history_index < state.history.len()
                    {
                        state.history_index += 1;
                        let text = state
                            .history
                            .get(state.history_index)
                            .unwrap_or(&state.history_draft);
                        state.draft.set(text);
                    } else if key.code == KeyCode::Down
                        && key.modifiers.is_empty()
                        && state.answer.is_none()
                        && state.draft.characters.is_empty()
                        && state.history_index == state.history.len()
                        && state.shells + state.monitors + state.crons > 0
                    {
                        state.open_tasks();
                    } else if (key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL))
                        || key.code == KeyCode::Esc
                    {
                        cancelled_handoff |= state.context_work().is_some_and(|work| work.handoff);
                        cancel(if key.code == KeyCode::Char('c') {
                            "Ctrl+C"
                        } else {
                            input_reader.esc_cancel_cause()
                        });
                        state.set_phase(Phase::Cancelled);
                        state.activity = "Cancelling".into();
                    } else if state.answer.is_none() && edit_draft(state, screen, key)? {
                        // The prompt's editing shortcuts, during the turn too.
                    } else {
                        match key.code {
                            KeyCode::Enter
                                if key.modifiers.contains(KeyModifiers::SHIFT)
                                    || key.modifiers.contains(KeyModifiers::ALT) =>
                            {
                                state.draft.insert("\n")
                            }
                            KeyCode::Char('j') if control => state.draft.insert("\n"),
                            // A trailing backslash continues on a new line, as at the idle prompt.
                            KeyCode::Enter
                                if state.answer.is_none()
                                    && state.draft.cursor == state.draft.characters.len()
                                    && state.draft.characters.last() == Some(&'\\') =>
                            {
                                state.draft.cut(state.draft.cursor - 1..state.draft.cursor);
                                state.draft.cursor = state.draft.characters.len();
                                state.draft.insert("\n");
                            }
                            KeyCode::Tab if state.answer.is_none() => {
                                state.queue_message(actions);
                            }
                            KeyCode::Enter => {
                                if let Some(message) = state.submit(actions) {
                                    screen.log(&message)?;
                                }
                            }
                            KeyCode::Backspace if state.draft.cursor > 0 => {
                                state.undo.push(state.draft.clone());
                                state.draft.cursor -= 1;
                                state.draft.cut(state.draft.cursor..state.draft.cursor + 1);
                            }
                            KeyCode::Delete
                                if state.draft.cursor < state.draft.characters.len() =>
                            {
                                state.undo.push(state.draft.clone());
                                state.draft.cut(state.draft.cursor..state.draft.cursor + 1);
                            }
                            KeyCode::Left => {
                                state.draft.cursor = state.draft.cursor.saturating_sub(1)
                            }
                            KeyCode::Right => {
                                state.draft.cursor =
                                    (state.draft.cursor + 1).min(state.draft.characters.len())
                            }
                            KeyCode::Home => state.draft.cursor = 0,
                            KeyCode::End => state.draft.cursor = state.draft.characters.len(),
                            KeyCode::Char(ch)
                                if !key
                                    .modifiers
                                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                            {
                                state.undo.push(state.draft.clone());
                                state.draft.insert(&ch.to_string())
                            }
                            _ => {}
                        }
                    }
                    if state.draft.characters.iter().collect::<String>() != before {
                        // A changed draft opens the menu again at its first match.
                        state.menu_hidden = false;
                        state.menu_selected = 0;
                    }
                    dirty = true;
                }
                Event::Mouse(mouse) => {
                    if mouse.kind == MouseEventKind::Drag(MouseButton::Left) {
                        drag_mouse = Some(mouse);
                    }
                    if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                        drag_mouse = None;
                    }
                    let page = (screen.size.1 as usize).saturating_sub(screen.composer_height);
                    let edge_drag = selection.can_scroll_with(page)
                        && mouse.kind == MouseEventKind::Drag(MouseButton::Left)
                        && (mouse.row == 0 || mouse.row as usize >= page.saturating_sub(1));
                    if selection.active() && !edge_drag {
                        if mouse.kind == MouseEventKind::Drag(MouseButton::Left) {
                            copy_click.event(mouse, None);
                            if selection.drag(mouse)? {
                                continue;
                            }
                        } else if selection.finish_drag(mouse)? {
                            continue;
                        }
                    }
                    if selection.can_scroll_with(page)
                        && (matches!(
                            mouse.kind,
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        ) || (mouse.kind == MouseEventKind::Drag(MouseButton::Left)
                            && (mouse.row == 0 || mouse.row as usize >= page.saturating_sub(1))))
                    {
                        if screen.drag_selection(
                            state,
                            &mut selection,
                            mouse,
                            mouse.kind == MouseEventKind::ScrollUp || mouse.row == 0,
                        )? {
                            last_drag = Instant::now();
                            continue;
                        }
                    }
                    let copy = if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
                        None
                    } else if screen.history_view.active() {
                        screen
                            .history_view
                            .row_index(mouse.row as usize, page)
                            .and_then(|index| {
                                screen.scrollback.copy_presentation(
                                    index,
                                    screen.size.0.saturating_sub(1) as usize,
                                )
                            })
                    } else {
                        screen
                            .scrollback
                            .copy_at(screen.top.unwrap_or(0), mouse.row)
                    };
                    if copy_click.event(mouse, copy) {
                        selection.clear()?;
                        continue;
                    }
                    if matches!(
                        mouse.kind,
                        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                    ) {
                        if let Some(choice) = state
                            .choice
                            .as_mut()
                            .filter(|choice| choice.command_preview())
                        {
                            if choice.expanded {
                                choice.scroll_preview(mouse.kind == MouseEventKind::ScrollUp, screen.size.0.saturating_sub(1) as usize, screen.size.1 as usize);
                                selection.clear()?;
                                screen.draw(state)?;
                            }
                            continue;
                        }
                    }
                    if matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) {
                        if !screen.history_view.active() && mouse.kind == MouseEventKind::ScrollDown {
                            continue;
                        }
                        selection.clear()?;
                        screen.pinned.expanded = false;
                        let size = crate::terminal::size();
                        screen.size = size;
                        let was_history = screen.history_view.active();
                        screen.refresh_history(state, size.0.saturating_sub(1) as usize, size.1);
                        screen.history_view.wheel(mouse.kind == MouseEventKind::ScrollUp, (size.1 as usize).saturating_sub(screen.composer_height))?;
                        if was_history && !screen.history_view.active() {
                            let top = screen.top.unwrap_or(0);
                            screen.pending = screen.scrollback.repaint(top, size.1, size.0);
                            screen.lines.clear();
                        }
                        screen.draw(state)?;
                        continue;
                    }
                    if screen.history_view.active() {
                        let composer = screen
                            .lines
                            .iter()
                            .rev()
                            .take(screen.composer_height)
                            .cloned()
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect::<Vec<_>>();
                        let snapshot = screen
                            .history_view
                            .screen_rows(screen.size.1 as usize, &composer);
                        let page = (screen.size.1 as usize).saturating_sub(composer.len());
                        let event = if (mouse.row as usize) >= screen.history_view.header_rows(page)
                            && (mouse.row as usize) < page
                            || selection.active() && selection.document()
                        {
                            selection.document_event(
                                mouse,
                                screen.history_view.document_rows(),
                                screen.history_view.top(),
                                page,
                                screen.history_view.header_rows(page),
                            )?
                        } else {
                            selection.screen_event(mouse, snapshot.clone())?
                        };
                        if let Some((characters, copied)) = selection.take_copy_feedback() {
                            selection_copy = Some((characters, copied));
                            selection_copy_at = Some(Instant::now());
                            screen.draw(state)?;
                            continue;
                        }
                        if let Some(click) = event {
                            if click.kind == MouseEventKind::Down(MouseButton::Left) {
                                if click.row as usize >= page && state.todo_preview.click(&snapshot, click.row) {
                                    screen.draw(state)?;
                                    continue;
                                }
                                if state.choice.is_none() {
                                    if let Some(hit) = agent_panel_hit(
                                        &snapshot,
                                        click.row as usize,
                                        state.agent_panel.len(),
                                    ) {
                                        match hit {
                                            AgentPanelHit::Main => {
                                                if state.agent_detail.take().is_some() {
                                                    screen.history_view.invalidate();
                                                    screen.lines.clear();
                                                }
                                            }
                                            AgentPanelHit::Agent(index) => {
                                                state.agent_detail =
                                                    Some(state.agent_panel[index].address.clone());
                                                last_agents = Instant::now() - Duration::from_secs(1);
                                                state.inspection_scroll = 0;
                                            }
                                        }
                                        screen.draw(state)?;
                                        continue;
                                    }
                                }
                                if (click.row as usize) < screen.history_view.header_rows(page) {
                                    let width = screen.size.0.saturating_sub(1) as usize;
                                    let row =
                                        screen.scrollback.expand_prompt(&screen.pinned.text, width);
                                    screen.refresh_history(state, width, screen.size.1);
                                    screen.history_view.open_at(row)?;
                                    screen.draw(state)?;
                                    continue;
                                }
                                if let Some(index) = screen.history_view.row_index(
                                    click.row as usize,
                                    (screen.size.1 as usize).saturating_sub(composer.len()),
                                ) {
                                    if screen.shell_rows.click(state, index) {
                                        screen.draw(state)?;
                                        continue;
                                    }
                                    if let Some(review) = screen.scrollback.review_presentation(
                                        index,
                                        screen.size.0.saturating_sub(1) as usize,
                                    ) {
                                        crate::terminal::file_review::show(review, &snapshot, &mut || {
                                            input_reader.next(Duration::from_millis(100))
                                        })?;
                                        screen.size = (0, 0);
                                    } else {
                                        screen.scrollback.click_presentation(
                                            index,
                                            screen.size.0.saturating_sub(1) as usize,
                                        );
                                    }
                                }
                            }
                            screen.draw(state)?;
                        }
                        continue;
                    }
                    let mut snapshot = screen.scrollback.screen(screen.top.unwrap_or(0), screen.size.1);
                    for (index, text) in screen.lines.iter().enumerate() {
                        if let Some(row) =
                            snapshot.get_mut(screen.top.unwrap_or(0) as usize + index)
                        {
                            *row = text.clone();
                        }
                    }
                    let event = selection.screen_event(mouse, snapshot.clone())?;
                    if let Some((characters, copied)) = selection.take_copy_feedback() {
                        selection_copy = Some((characters, copied));
                        selection_copy_at = Some(Instant::now());
                        screen.draw(state)?;
                        continue;
                    }
                    let Some(mouse) = event else {
                        continue;
                    };
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && state.choice.is_none()
                    {
                        if mouse.row >= screen.top.unwrap_or(0) && state.todo_preview.click(&snapshot, mouse.row) {
                            screen.draw(state)?;
                            continue;
                        }
                        if let Some(hit) = agent_panel_hit(
                            &snapshot,
                            mouse.row as usize,
                            state.agent_panel.len(),
                        ) {
                            match hit {
                                AgentPanelHit::Main => {
                                    if state.agent_detail.take().is_some() {
                                        screen.history_view.invalidate();
                                        screen.pending = screen.scrollback.repaint(
                                            screen.top.unwrap_or(0),
                                            screen.size.1,
                                            screen.size.0,
                                        );
                                        screen.lines.clear();
                                        screen.draw(state)?;
                                    }
                                }
                                AgentPanelHit::Agent(index) => {
                                    state.agent_detail =
                                        Some(state.agent_panel[index].address.clone());
                                    last_agents = Instant::now() - Duration::from_secs(1);
                                    state.inspection_scroll = 0;
                                }
                            }
                            continue;
                        }
                    }
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && screen.pinned.click(mouse.row)
                    {
                        screen.pinned.expanded = false;
                        let width = screen.size.0.saturating_sub(1) as usize;
                        let row = screen.scrollback.expand_prompt(&screen.pinned.text, width);
                        screen.refresh_history(state, width, screen.size.1);
                        screen.history_view.open_at(row)?;
                        screen.draw(state)?;
                        continue;
                    }
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                        if let Some(id) = screen
                            .scrollback
                            .prompt_at(screen.top.unwrap_or(0), mouse.row)
                        {
                            let width = screen.size.0.saturating_sub(1) as usize;
                            let row = screen.scrollback.expand_prompt_id(id, width);
                            screen.refresh_history(state, width, screen.size.1);
                            screen.history_view.open_at(row)?;
                            screen.draw(state)?;
                            continue;
                        }
                        if let Some(review) = screen
                            .scrollback
                            .review_at(screen.top.unwrap_or(0), mouse.row)
                        {
                            crate::terminal::file_review::show(review, &snapshot, &mut || {
                                input_reader.next(Duration::from_millis(100))
                            })?;
                            screen.size = (0, 0);
                            screen.draw(state)?;
                            continue;
                        }
                    }
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && mouse
                            .row
                            .checked_sub(screen.top.unwrap_or(0))
                            .is_some_and(|row| screen.shell_rows.click(state, row as usize))
                    {
                        screen.draw(state)?;
                        continue;
                    }
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                        if let Some(choice) = state.choice.as_mut().filter(|choice| choice.command_preview()) {
                            let origin = screen.top.unwrap_or(0) as usize + screen.padding;
                            let total = screen.lines.len().saturating_sub(screen.padding);
                            if (mouse.row as usize).checked_sub(origin).is_some_and(|row| choice.click_preview(row, total)) {
                                screen.draw(state)?;
                                continue;
                            }
                        }
                    }
                    // The details panel is live content at the top of the frame.
                    let origin = screen.top.unwrap_or(0);
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && screen.top.is_some_and(|top| mouse.row < top)
                    {
                        // A click on a tool result above the frame shows it in
                        // full; another click shows the short form again.
                        dirty |= screen.toggle_block(mouse.row);
                    } else if let Some(row) = mouse.row.checked_sub(origin) {
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && screen.panel_toggle.is_some_and(|hit| {
                                hit.contains(row as usize, mouse.column as usize)
                            })
                        {
                            state.details.toggle();
                            dirty = true;
                        } else if (row as usize) < screen.panel_height {
                            match mouse.kind {
                                MouseEventKind::ScrollDown => {
                                    state.details.scroll_by(1, screen.panel_viewport);
                                    dirty = true;
                                }
                                MouseEventKind::ScrollUp => {
                                    state.details.scroll_by(-1, screen.panel_viewport);
                                    dirty = true;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Event::Paste(text) => {
                    screen.history_view.close()?;
                    // A dragged or pasted image file shows as `[Image #N]`, as at the prompt.
                    if state.answer.is_some() {
                        state.draft.insert(&text);
                    } else {
                        state.undo.push(state.draft.clone());
                        if let Some(path) = crate::images::pasted_path(&text) {
                            state
                                .draft
                                .insert(&format!("{} ", crate::images::attach(path)));
                        } else if let Some(warning) = state.draft.insert_paste(&text) {
                            screen.log(&warning)?;
                        }
                    }
                    dirty = true;
                }
                Event::Resize(columns, rows) => {
                    if screen.size == (columns, rows) {
                        continue;
                    }
                    selection.discard();
                    screen.scrollback.reflow(columns as usize);
                    if screen.history_view.active() {
                        screen.size = (columns, rows);
                        screen.refresh_history(state, columns.saturating_sub(1) as usize, rows);
                    } else {
                        // Padding in the old frame is free space, not transcript.
                        let reserved = if screen.scrollback.has_welcome() {
                            screen.composer_height
                        } else {
                            screen.lines.len()
                        };
                        let bottom = rows
                            .saturating_sub(reserved as u16)
                            .min(rows.saturating_sub(1));
                        let bottom = screen.scrollback.repaint_bottom(bottom, columns);
                        screen.scrollback.update_welcome(bottom as usize);
                        screen.pending = screen.scrollback.repaint(bottom, rows, columns);
                        screen.logs.clear();
                        screen.lines.clear();
                        screen.top = Some(bottom);
                        screen.size = (columns, rows);
                    }
                    dirty = true;
                }
                _ => {}
            }
        }
        let drag_page = (screen.size.1 as usize).saturating_sub(screen.composer_height);
        if selection.can_scroll_with(drag_page) && last_drag.elapsed() >= Duration::from_millis(80)
        {
            if let Some(mouse) = drag_mouse {
                if mouse.row == 0 || mouse.row as usize >= drag_page.saturating_sub(1) {
                    screen.drag_selection(state, &mut selection, mouse, mouse.row == 0)?;
                    last_drag = Instant::now();
                }
            }
        }
        if let Some(counts) = &state.background_counts {
            let latest = counts.current();
            if (state.shells, state.monitors, state.crons) != latest {
                (state.shells, state.monitors, state.crons) = latest;
                dirty = true;
            }
        }
        if last_agents.elapsed() >= Duration::from_secs(1) {
            last_agents = Instant::now();
            if let Some((context, parent)) = &agent_context {
                let (background, agents) = crate::background_commands::panel_agents(
                    context,
                    parent,
                    &state.foreground_agents,
                );
                crate::terminal::title::background(background > 0);
                state.agent_panel = agents;

                if let Some(id) = &state.agent_detail { agent_preview = crate::background_commands::agent_execution(context, id); }
                dirty = true;
            }
        }
        if crate::vault_panel::has_arguments(&state.draft.characters) {
            state.draft.set(crate::vault_panel::REJECTED);
        }
        if last_tick.elapsed() >= Duration::from_millis(120) {
            last_tick = Instant::now();
            state.frame = state.frame.wrapping_add(1);
            dirty = true;
        }
        if let Some(id) = &state.inspected_shell {
            if !state.running.iter().any(|c| &c.id == id) {
                state.inspected_shell = None;
                dirty = true;
            }
        }
        if dirty && !selection.retained() {
            if let Some(view) = &mut subagents {
                view.draw()?;
            } else if let Some(text) = &state.status_page {
                draw_inspection(
                    &format!("{} · ↑/↓ scroll · Esc to close", state.inspection_title),
                    text,
                    false,
                    state.inspection_scroll,
                )?;
            } else {
                screen.draw(state)?;
                if state.agent_detail.is_some() && agent_context.is_some() {
                    draw_inspection(
                        "Agent execution · ↑/↓ scroll · Esc to close",
                        &agent_preview,
                        true,
                        state.inspection_scroll,
                    )?;
                }
            }
        }
        if subagents.is_none() && state.status_page.is_none() && state.agent_detail.is_none() {
            paint_selection_badge(screen, &selection, selection_copy, &mut badge)?;
        } else {
            badge.clear()?;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::terminal) enum AgentPanelHit {
    Main,
    Agent(usize),
}

pub(in crate::terminal) fn agent_panel_hit(rows: &[String], row: usize, count: usize) -> Option<AgentPanelHit> {
    let main = rows
        .iter()
        .position(|line| crate::terminal::markdown::plain_rendered(line).trim() == "● main")?;
    if row == main {
        return Some(AgentPanelHit::Main);
    }
    row.checked_sub(main + 1)
        .filter(|index| {
            *index < count
                && rows
                    .get(row)
                    .is_some_and(|line| !line.contains("more agents"))
        })
        .map(AgentPanelHit::Agent)
}

pub(in crate::terminal) fn agent_row_at(rows: &[String], row: usize, count: usize) -> Option<usize> {
    match agent_panel_hit(rows, row, count) {
        Some(AgentPanelHit::Agent(index)) => Some(index),
        _ => None,
    }
}

pub(super) fn flush_notices(state: &mut State, screen: &mut Frame) -> io::Result<()> {
    for notice in std::mem::take(&mut state.notices) {
        screen.separate_block();
        screen.log(&notice)?;
    }
    Ok(())
}
