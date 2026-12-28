//! The model loop over the OpenAI Chat Completions and Responses protocols.
use super::*;
use crate::native_engine::tool_json;

impl ToolLoopExecutor {
    pub(super) async fn execute_openai_loop(
        &mut self,
        gate: &AutoCompactionGate,
    ) -> Result<(String, Option<String>)> {
        self.apply_reasoning_prompt();
        let messages = self.build_openai_messages()?;
        self.continue_openai(
            gate,
            Continuation {
                messages,
                iteration: 0,
                text: String::new(),
                after_tools: false,
            },
        )
        .await
    }

    pub(super) async fn continue_openai(
        &mut self,
        gate: &AutoCompactionGate,
        cursor: Continuation<OpenAIMessage>,
    ) -> Result<TurnOutput> {
        use std::ops::ControlFlow::{Break, Continue};
        // Read once per turn. The opt-in replay covers the Chat Completions
        // transport only, and both the built-in and direct routes resolve
        // through it; other protocols keep their existing behaviour.
        let post_content_recovery =
            crate::config::OrchestrationConfig::post_content_timeout_recovery()
                && super::super::provider_runtime::chat_completions_eligible(&self.provider);
        // The budget getter caches built-in defaults after a parse error, so a
        // fallible load runs first while the feature is enabled.
        let recovery_limit = if post_content_recovery {
            crate::config::OrchestrationConfig::init_global()?;
            Some(crate::performance::AttemptBudget::configured().max())
        } else {
            None
        };
        let limit = self.max_tool_iterations;
        let start = cursor.iteration;
        let state = (self, TurnState::new(cursor));
        let run = deepseek_code_agent_core::drive(start, limit, state, |round, (engine, state)| {
            engine.openai_step(gate, round, state, recovery_limit)
        });
        match run.await? {
            Break(done) => Ok(done),
            Continue((engine, state)) => engine.iteration_limit(state.text).await,
        }
    }

    // Erase the future here to bound the Send proof across provider switches.
    fn openai_step<'a>(
        &'a mut self,
        gate: &'a AutoCompactionGate,
        round: deepseek_code_agent_core::Round,
        mut state: TurnState<OpenAIMessage>,
        recovery_limit: Option<u32>,
    ) -> futures::future::BoxFuture<'a, Result<Step<'a, OpenAIMessage>>> {
        use std::ops::ControlFlow::Break;
        Box::pin(async move {
            let iteration = round.index;
            let post_content_recovery = recovery_limit.is_some();
            let mut conversation_messages = std::mem::take(&mut state.messages);
            let mut full_text = std::mem::take(&mut state.text);
            gate.begin_iteration(iteration);
            self.begin_checkpoint_step(iteration).await;
            self.refresh_provider()?;
            if !super::super::provider_runtime::responses_api(&self.provider) {
                // A live provider switch must not translate developer instructions to user text.
                conversation_messages.retain(|row| rendering::goal_update(row).is_none());
            }
            if self.provider.provider.api_format != ApiFormat::OpenAI {
                let messages = provider_transcript::anthropic(conversation_messages)?;
                if self.in_flight_window.is_some() {
                    self.messages = messages
                        .iter()
                        .map(serde_json::to_value)
                        .collect::<serde_json::Result<_>>()?;
                }
                return self
                    .continue_anthropic(
                        gate,
                        Continuation {
                            messages,
                            iteration,
                            text: full_text,
                            after_tools: state.after_tools,
                        },
                    )
                    .await
                    .map(Break);
            }
            let base_url = self.provider.provider.base_url.clone();
            let model_id = self.provider.model.id.clone();
            let api_key_len = self.provider.provider.api_key.len();
            self.ensure_permission_continuation()?;
            self.resume_pending_owned_children().await;
            let cwd_notices = self.recover_removed_workspace(iteration)?;
            self.retain_in_flight_additions(&conversation_messages)?;
            if iteration == 0 {
                let anchor = self.turn_start_anchor();
                self.anchor_reminders(anchor, conversation_messages.len());
            }
            let queued = self
                .deliver_queued_inputs(std::mem::take(&mut state.after_tools))
                .await?;
            let peers = self.drain_peer_messages()?;
            if queued.iter().any(|input| input.message_id.is_some()) || !peers.is_empty() {
                self.publish_input_segment_rollover(&mut full_text).await?;
            }
            let note_after = self.note_mid_turn_input(&queued);
            let memory_changed = self.refresh_memory(&mut conversation_messages)?;
            if memory_changed || (iteration > 0 && self.boundary_changed()?) {
                self.reload_session_history()?;
                conversation_messages = self.build_openai_messages()?;
                if note_after.is_some() && self.in_flight_window.is_some() {
                    // A compacted live window is kept as sent, without replay.
                    conversation_messages.push(rendering::openai_user_text(rendering::MID_TURN_INPUT.into()));
                }
                // The rebuilt window ends at the saved history's last row.
                let anchor = self.turn_start_anchor();
                self.anchor_reminders(anchor, conversation_messages.len());
            } else if !queued.is_empty() || !peers.is_empty() {
                // Append queued/background notifications and peer messages in place
                // so native Responses items and prompt cache prefixes stay intact.
                for (index, input) in queued.iter().enumerate() {
                    let content = multimodal::openai_content(&input.content)?;
                    conversation_messages.push(OpenAIMessage {
                        role: "user".into(),
                        content,
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: None,
                        provider_content: None,
                    });
                    self.remember_live_input(input, &conversation_messages)?;
                    if note_after == Some(index) {
                        conversation_messages.push(rendering::openai_user_text(rendering::MID_TURN_INPUT.into()));
                    }
                }
                for peer in &peers {
                    conversation_messages.push(OpenAIMessage {
                        role: "user".into(),
                        content: OpenAIContent::Text(peer.text.clone()),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: None,
                        provider_content: None,
                    });
                    self.remember_live_input(peer, &conversation_messages)?;
                }
                self.anchor_after_input(
                    peers.last().or(queued.last()),
                    conversation_messages.len(),
                );
            }
            let durable_len = conversation_messages.len();
            for notice in cwd_notices {
                self.push_openai_reminder(&mut conversation_messages, notice);
            }
            for context in self.drain_async_hook_messages() {
                // Async hook output is delivered once: it stays out of the
                // recorded reminders, so a resumed history does not repeat it.
                conversation_messages.push(OpenAIMessage {
                    role: "user".into(),
                    content: OpenAIContent::Text(format!(
                        "<system-reminder>\nAsync hook context:\n{context}\n</system-reminder>"
                    )),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                    provider_content: None,
                });
            }
            for alert in self.drain_resource_alerts().await {
                self.push_openai_reminder(&mut conversation_messages, alert.notification());
            }
            for content in self.drain_approval_notes().into_iter().map(Value::String) {
                let content = multimodal::openai_content(&content)?;
                conversation_messages.push(OpenAIMessage {
                    role: "user".into(),
                    content,
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                    provider_content: None,
                });
            }
            for reminder in std::mem::take(&mut self.pending_tool_load_reminders) {
                self.push_openai_reminder(&mut conversation_messages, reminder);
            }
            if let Some(reminder) = self.sync_mcp_tools_if_changed().await? {
                self.push_openai_reminder(&mut conversation_messages, reminder);
            }
            if iteration == 0 {
                let trail = TodoTrail::of_openai(&conversation_messages);
                if let Some(reminder) = self.build_turn_start_todo_reminder(trail).await {
                    self.push_openai_reminder(&mut conversation_messages, reminder);
                }
            }

            self.auto_history = conversation_messages
                .iter()
                .filter_map(|message| serde_json::to_value(message).ok())
                .collect();
            if self.response_schema.is_some() {
                full_text.clear();
            }
            tracing::info!(
                module = "OpenAILoop",
                "Iteration {}/{:?} starting, base_url={}, model={}",
                iteration + 1,
                self.max_tool_iterations,
                base_url,
                model_id
            );
            tracing::info!(module = "OpenAILoop", "API key length={}", api_key_len);

            let mut request_messages = conversation_messages.clone();
            let mut active_durable_len = durable_len;
            let mut mid_turn_managed = false;
            if iteration > 0 {
                match Box::pin(self.maybe_compact_mid_turn(
                    gate,
                    &full_text,
                    &mut request_messages,
                    active_durable_len,
                    Self::render_openai_rows,
                ))
                .await?
                {
                    history_replay::MidTurnCompact::Cancelled => {
                        return Ok(Break((full_text, Some("interrupted".to_string()))));
                    }
                    history_replay::MidTurnCompact::Compacted => {
                        conversation_messages = request_messages.clone();
                        active_durable_len = request_messages.len();
                        full_text.clear();
                        mid_turn_managed = true;
                    }
                    history_replay::MidTurnCompact::Synced => {
                        conversation_messages = request_messages.clone();
                        active_durable_len = request_messages.len();
                        mid_turn_managed = true;
                    }
                    history_replay::MidTurnCompact::Managed => {
                        mid_turn_managed = true;
                    }
                    history_replay::MidTurnCompact::Unmanaged => {}
                }
            }
            if Box::pin(self.replay_window(
                gate,
                &mut request_messages,
                Some(active_durable_len),
                mid_turn_managed,
                Self::render_openai_rows,
            ))
            .await?
            {
                conversation_messages = request_messages.clone();
            }
            if let Some(role) = self.role_after_compaction()? {
                self.push_openai_reminder(&mut request_messages, role);
                conversation_messages = request_messages.clone();
            }
            if let Some(update) = self.goal_delta(&request_messages)? {
                conversation_messages.push(update.clone());
                request_messages.push(update);
            }

            // Only this request copy changes; saved messages keep their images.
            crate::native_engine::image_context::prepare_openai(
                &mut request_messages,
                &self.provider.model,
            );
            let ocr_events = self.event_tx.clone();
            crate::ocr::policy::apply_openai_messages_with_progress(
                &mut request_messages,
                &self.provider.model,
                Some(&mut |progress| {
                    let _ = ocr_events.try_send(EngineEvent::OcrProgress(progress));
                }),
            )
            .await;

            let round_text_start = full_text.len();
            // One snapshot per request: the definitions, the request snapshot
            // and the tool directory all come from the same settings and
            // catalog read, so a hot change cannot make them disagree.
            self.load_tools_for_state(false);
            let prepared = self.prepare_request()?;
            let PreparedRequest {
                tools,
                system_prompt,
                ..
            } = prepared;
            self.recall_browser_binding(&request_messages);
            if let Some(reminder) = self.browser_binding_reminder(&tools) {
                self.push_openai_reminder(&mut conversation_messages, reminder.clone());
                request_messages.push(rendering::openai_user_text(reminder));
            }
            let root = self.tool_root().to_owned();
            let writes = self
                .turn_writes
                .reminders(self.context_boundary_id.as_deref(), &root);
            if let Some(receipt) = writes {
                self.push_openai_reminder(&mut conversation_messages, receipt.clone());
                request_messages.push(rendering::openai_user_text(receipt));
            }
            match self.context_usage_reminder(&tools) {
                Some(rendering::UsageReminder::Advisory(text)) => {
                    self.push_openai_reminder(&mut conversation_messages, text.clone());
                    request_messages.push(rendering::openai_user_text(text));
                }
                // Keep the sent prefix in this loop, but never replay the order to compact.
                Some(rendering::UsageReminder::CompactNow(text)) => {
                    let message = rendering::openai_user_text(text);
                    conversation_messages.push(message.clone());
                    request_messages.push(message);
                }
                None => {}
            }
            if let Some(reminder) = self.recovery_reminder(iteration, &queued, &tools)? {
                self.push_openai_reminder(&mut conversation_messages, reminder.clone());
                request_messages.push(rendering::openai_user_text(reminder));
            }
            self.prepend_session_prefix(&mut request_messages)?;
            self.exposed_tools = Some(tools.iter().map(|tool| tool.name.clone()).collect());
            let transport = self.provider.provider.builtin_id.as_ref().and_then(|_| {
                super::super::provider_runtime::resolved_transport(&self.provider).ok()
            });
            let codex = matches!(transport, Some(("openai-codex-responses", _)));
            let responses = matches!(transport, Some((_, "openai-responses")));
            // One attempt of this model step. A stalled attempt that is replaced
            // must leave nothing behind, so the parser state belongs to the
            // attempt and is only committed here once it succeeds.
            let mut has_tool_calls;
            let mut assistant_content: Option<OpenAIContent>;
            let mut assistant_reasoning: Option<String>;
            let mut assistant_provider_content: Option<Value>;
            let mut assistant_tool_calls: Vec<crate::native_engine::openai_client::OpenAIToolCall> =
                Vec::new();
            let mut openai_tool_args: HashMap<usize, (String, String, String)> = HashMap::new();
            // Ordered text/thinking of this attempt, held while staging is on.
            let mut staged: Vec<(bool, String)> = Vec::new();
            // A replacement shares the step's remaining connection attempts.
            let mut replacement: Option<(String, u32)> = None;
            let mut connection_interrupted = false;
            let continuation_attempts = state.continuation_attempts.take();
            let can_continue =
                state.output_recoveries < MAX_OUTPUT_RECOVERIES && round.can_continue;
            let step_request_id: Option<String>;
            'attempt: loop {
                // A pending replacement never opens for a consumer that has
                // already gone away.
                if (replacement.is_some() || continuation_attempts.is_some()) && self.event_tx.is_closed() {
                    staged.clear();
                    openai_tool_args.clear();
                    return Ok(Break((full_text, Some("interrupted".to_string()))));
                }
                has_tool_calls = false;
                let mut tool_started = false;
                let mut pending_function = false;
                assistant_content = None;
                assistant_reasoning = None;
                assistant_provider_content = None;
                assistant_tool_calls.clear();
                openai_tool_args.clear();
                staged.clear();
                // The pre-C loop kept one stop reason for the whole turn; only
                // the staging path needs a fresh one per attempt.
                if post_content_recovery {
                    state.stop_reason = None;
                }
                self.streaming_tool_args.clear();
                let mut snapshot = json!({
                    "id": uuid::Uuid::new_v4().to_string(),
                    "number": iteration + 1,
                    "startedAt": chrono::Utc::now().timestamp_millis(),
                    "model": self.provider.model.id,
                    "providerId": self.provider.provider.id,
                    "providerName": self.provider.provider.name,
                    "apiFormat": self.provider.provider.api_format,
                    "maxOutputTokens": null,
                    "contextWindow": self.provider.model.context_window.map(|n| n as usize).unwrap_or_else(|| TokenCounter::get_model_context_limit(&self.provider.model.id)),
                    "reservedForCompletion": (self.max_tokens as u64) * 2,
                    "effort": self.provider.model.effort,
                    "systemPrompt": system_prompt.as_deref(),
                    "systemMessages": request_messages.iter().filter(|m| m.role == "system").collect::<Vec<_>>(),
                    "tools": tools,
                    "contextBoundary": self.context_boundary(),
                    "source": "native_engine",
                });
                // Only a replacement names the attempt it replaces, so an
                // initial request keeps the pre-C snapshot shape exactly.
                if let Some((replaced, _)) = &replacement {
                    snapshot["replacesRequestId"] = json!(replaced);
                }
                self.mark_operator_request(&mut snapshot);
                let mut request_trace = RequestTrace::new(snapshot);
                let _ = self
                    .event_tx
                    .send(EngineEvent::RequestSnapshot(request_trace.started()))
                    .await;
                // Real HTTP attempts observed by the send layer, so a clean
                // end-of-stream still reports a count instead of "unknown".
                let http_attempts: crate::performance::AttemptCounter;
                let mut context_capture = request_trace.capture_context(self.event_tx.clone());
                context_capture.native_window = request_messages
                    .iter()
                    .filter_map(|m| m.provider_content.as_ref())
                    .find(|v| v["compaction"] == true && v["usage"]["output_tokens"].is_u64())
                    .cloned()
                    .map(Arc::new);
                context_capture.suggestion = self.suggestion.clone();
                context_capture.session_prefix_len = self.session_prefix.len();

                let stream = match replacement
                    .as_ref()
                    .map(|(_, n)| *n)
                    .or(continuation_attempts)
                {
                    None => {
                        self.openai_client
                            .send_message_stream_counted(
                                &self.provider,
                                request_messages.clone(),
                                system_prompt.as_deref(),
                                tools.clone(),
                                self.max_tokens,
                                Some(&context_capture),
                            )
                            .await
                    }
                    // An already closed receiver must not poll the opener at all.
                    Some(remaining) => {
                        // A proxy may still be restarting on the first reconnect.
                        // The opt-in Chat replay still authorizes only one POST.
                        let budget = if codex || replacement.is_none() {
                            crate::performance::AttemptBudget::new(remaining)
                        } else {
                            crate::performance::AttemptBudget::single_attempt()
                        };
                        tokio::select! {
                            biased;
                            _ = self.event_tx.closed() => {
                                staged.clear();
                                openai_tool_args.clear();
                                return Ok(Break((full_text, Some("interrupted".to_string()))));
                            }
                            opened = self.openai_client.send_message_stream_counted_budget(
                                &self.provider,
                                request_messages.clone(),
                                system_prompt.as_deref(),
                                tools.clone(),
                                self.max_tokens,
                                Some(&context_capture),
                                budget,
                            ) => opened,
                        }
                    }
                };

                let mut stream = match stream {
                    Ok((s, attempts)) => {
                        tracing::info!(module = "OpenAILoop", "Stream created successfully");
                        http_attempts = attempts;
                        s
                    }
                    Err(e) => {
                        // Keep the typed cause for classification; only sanitized
                        // text reaches events, snapshots and session records.
                        let diagnostic = crate::performance::request_diagnostic(&e);
                        tracing::error!(
                            module = "OpenAILoop",
                            "Stream creation FAILED: {}",
                            diagnostic
                        );
                        let mut snapshot = request_trace.finish("error", Some(&diagnostic));
                        if let Some(failure) = crate::performance::find_failure(&e) {
                            snapshot["failure"] = failure.as_json();
                        }
                        let _ = self
                            .event_tx
                            .send(EngineEvent::RequestSnapshot(snapshot))
                            .await;
                        let _ = self.event_tx.send(EngineEvent::Error(diagnostic)).await;
                        return Err(e.context("API request failed"));
                    }
                };

                // One start per logical response, announced once the provider has
                // accepted the request. Compatible providers repeat
                // "role":"assistant" in every chunk; those are deltas of the same
                // response. A request that fails before any response is not a
                // round, and send-layer retries do not create a second start. A
                // recovered step keeps the start its abandoned attempt announced.
                if replacement.is_none() {
                    let _ = self
                        .event_tx
                        .send(EngineEvent::MessageStart {
                            model: self.provider.model.id.clone(),
                        })
                        .await;
                }
                let mut sse_buffer = String::new();
                let replacing = replacement.is_some() || continuation_attempts.is_some();
                let mut guard = tool_json::Guard::default();
                let mut runaway = false;

                'read: loop {
                    // The replacement is abandoned the moment its consumer goes
                    // away; the ordinary read path keeps its existing shape.
                    let chunk_result = if replacing {
                        tokio::select! {
                            biased;
                            _ = self.event_tx.closed() => {
                                staged.clear();
                                openai_tool_args.clear();
                                return Ok(Break((full_text, Some("interrupted".to_string()))));
                            }
                            chunk = stream.next() => match chunk {
                                Some(chunk) => chunk,
                                None if !sse_buffer.is_empty() => Ok("\n\n".to_string()),
                                None => break,
                            },
                        }
                    } else {
                        match stream.next().await {
                            Some(chunk) => chunk,
                            None if !sse_buffer.is_empty() => Ok("\n\n".to_string()),
                            None => break,
                        }
                    };
                    if self.event_tx.is_closed() {
                        break;
                    }
                    let chunk = match chunk_result {
                        Ok(c) => c,
                        Err(e) if e.is::<tool_json::ExcessWhitespace>() => {
                            runaway = true;
                            break;
                        }
                        Err(e) => {
                            // No replay after exposed content by default; keep partial
                            // output and report the stage, attempts and sanitized cause.
                            let failure = crate::performance::RequestFailure::stream(
                                &e,
                                http_attempts.attempts(),
                                http_attempts.status(),
                                request_trace.first_content_observed(),
                            );
                            let diagnostic = failure.diagnostic();
                            // Only a transport interruption before a terminal signal
                            // is recoverable, including one that a proxy reports,
                            // never a provider error or invalid event.
                            let attempts = http_attempts.attempts().unwrap_or(1);
                            let remaining = replacement
                                .as_ref()
                                .map(|(_, limit)| *limit)
                                .or(continuation_attempts)
                                .or(recovery_limit)
                                .unwrap_or_else(|| {
                                    crate::performance::AttemptBudget::configured().max()
                                })
                                .saturating_sub(attempts);
                            let can_recover = remaining > 0
                                && !self.event_tx.is_closed()
                                && failure.class() == crate::performance::ErrorClass::Transient
                                && (failure.is_stream_body_timeout()
                                    || failure.is_stream_body_disconnect())
                                && failure.terminal_marker_observed() != Some(true)
                                && !request_trace.post_content_recovery_blocked();
                            // Responses marks a tool start before it has a complete call.
                            let codex_interrupted =
                                codex && can_recover && !tool_started && !has_tool_calls;
                            let replay = if codex {
                                codex_interrupted
                                    && assistant_content.is_none()
                                    && assistant_reasoning.is_some()
                            } else {
                                // Only plain HTTP Responses can replace an interrupted
                                // local function before dispatch. A stall isn't a disconnect.
                                let partial_function = responses
                                    && pending_function
                                    && failure.is_stream_body_disconnect();
                                let committed_call = responses && has_tool_calls;
                                can_recover
                                    && !http_attempts.websocket()
                                    && (!tool_started || partial_function)
                                    && !committed_call
                                    && request_trace.openai_recovery_content_observed()
                                    && (assistant_content.is_none()
                                        || (failure.is_stream_body_timeout()
                                            && post_content_recovery))
                            };
                            tracing::error!(
                                module = "OpenAILoop",
                                "Stream chunk error: {}",
                                diagnostic
                            );
                            if replay && !state.recovery_used {
                                let request_id = request_trace.started()["id"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned();
                                // The abandoned attempt keeps its own diagnostic
                                // blocks but owns no terminal result.
                                let mut abandoned =
                                    request_trace.finish("error", Some(&diagnostic));
                                abandoned["failure"] = failure.as_json();
                                abandoned["abandonedForRecovery"] = json!(true);
                                let _ = self
                                    .event_tx
                                    .send(EngineEvent::RequestSnapshot(abandoned))
                                    .await;
                                drop(stream);
                                let delay = crate::performance::retry_events::delay(attempts, None);
                                crate::performance::retry_events::emit_post_content_retry(
                                    self.event_tx.clone(),
                                    &request_id,
                                    attempts,
                                    failure.as_json(),
                                    delay,
                                )
                                .await;
                                // The same cancellable backoff, with closure
                                // prioritised: a consumer that goes away here
                                // issues no replacement POST.
                                tokio::select! {
                                    biased;
                                    _ = self.event_tx.closed() => {
                                        staged.clear();
                                        openai_tool_args.clear();
                                        return Ok(Break((full_text, Some("interrupted".to_string()))));
                                    }
                                    _ = tokio::time::sleep(delay) => {}
                                }
                                // `closed()` can become ready together with the
                                // timer, so the outcome is rechecked before the
                                // replacement is opened.
                                if self.event_tx.is_closed() {
                                    staged.clear();
                                    openai_tool_args.clear();
                                    return Ok(Break((full_text, Some("interrupted".to_string()))));
                                }
                                state.recovery_used = true;
                                replacement = Some((request_id, remaining));
                                continue 'attempt;
                            }
                            // Final failure: commit only this attempt's staged output.
                            if !self.event_tx.is_closed() {
                                full_text
                                    .push_str(&flush_staged(&self.event_tx, &mut staged).await);
                            } else {
                                staged.clear();
                            }
                            let resume = can_continue
                                && !self.event_tx.is_closed()
                                && remaining > 0
                                && ((can_recover
                                    && !tool_started
                                    && !has_tool_calls
                                    && (codex
                                        || http_attempts.websocket()
                                        || (responses && failure.is_stream_body_disconnect()))
                                    && assistant_content.is_some()
                                    && self.response_schema.is_none())
                                    || (failure.is_continuation_reset()
                                        && failure.content_started() == Some(true)
                                        && failure.terminal_marker_observed() != Some(true)));
                            let mut snapshot = request_trace.finish("error", Some(&diagnostic));
                            snapshot["failure"] = failure.as_json();
                            if resume {
                                snapshot["abandonedForRecovery"] = json!(true);
                            }
                            step_request_id = snapshot["id"].as_str().map(str::to_owned);
                            let _ = self
                                .event_tx
                                .send(EngineEvent::RequestSnapshot(snapshot))
                                .await;
                            // Never replay an exposed step. Like a cut-off answer,
                            // continue with the delivered text and no uncommitted calls.
                            if resume && !self.event_tx.is_closed() {
                                self.acknowledge_model_inputs()?;
                                connection_interrupted = true;
                                state.continuation_attempts = Some(remaining);
                                break 'attempt;
                            }
                            let _ = self.event_tx.send(EngineEvent::Error(diagnostic)).await;
                            let _ = self
                                .event_tx
                                .send(EngineEvent::MessageStop {
                                    full_text: full_text.clone(),
                                    stop_reason: Some("stream_error".to_string()),
                                })
                                .await;
                            drop(stream);
                            return Ok(Break((full_text, Some("stream_error".to_string()))));
                        }
                    };

                    sse_buffer.push_str(&chunk);
                    let consumed = consume_sse_payloads(&sse_buffer);
                    sse_buffer = consumed.remainder;

                    for payload in &consumed.payloads {
                        if payload == "[DONE]" {
                            request_trace.mark_completed();
                            continue;
                        }

                        let event: Value = match serde_json::from_str(payload) {
                            Ok(v) => v,
                            Err(_) => continue,
                        };

                        request_trace.observe_openai(&event);
                        tool_started |= event["response_content_started"] == true;
                        if let Some(pending) = event["response_function_pending"].as_bool() {
                            pending_function = pending;
                        }
                        if let Some(content) = event.get("provider_content") {
                            // Opaque provider state belongs to the account and model that issued
                            // it; record both so a later turn can decide whether to replay it.
                            let mut native = content.clone();
                            if let Some(object) = native.as_object_mut() {
                                object.insert("provider".into(), json!(self.provider.provider.id));
                                object.insert("model".into(), json!(self.provider.model.id));
                            }
                            crate::tools::bash_credentials::native(&mut native);
                            request_trace.set_responses_output(&native);
                            assistant_provider_content = Some(native);
                        }
                        // Usage-only final chunks have no choices and must still be recorded.
                        if let Some(usage) = event.get("usage").filter(|usage| usage.is_object()) {
                            let _ = self
                                .event_tx
                                .send(EngineEvent::RequestSnapshot(request_trace.started()))
                                .await;
                            let _ = self
                                .event_tx
                                .send(EngineEvent::Usage(request_trace.usage_event(usage)))
                                .await;
                        }
                        let choices = match event.get("choices").and_then(|c| c.as_array()) {
                            Some(c) => c,
                            None => continue,
                        };

                        for choice in choices {
                            let delta = match choice.get("delta") {
                                Some(d) => d,
                                None => continue,
                            };

                            // Emit reasoning before content when a provider packs the final
                            // thinking token and first answer token into the same SSE delta.
                            if let Some(reasoning) = delta
                                .get("reasoning_content")
                                .and_then(|r| r.as_str())
                                .or_else(|| delta.get("reasoning").and_then(|r| r.as_str()))
                            {
                                if !reasoning.is_empty() {
                                    match &mut assistant_reasoning {
                                        None => assistant_reasoning = Some(reasoning.to_string()),
                                        Some(r) => r.push_str(reasoning),
                                    }
                                    emit_or_stage(
                                        &self.event_tx,
                                        &mut staged,
                                        true,
                                        reasoning,
                                        post_content_recovery
                                            || (codex
                                                && !state.recovery_used
                                                && assistant_content.is_none()),
                                    )
                                    .await;
                                }
                            }

                            if let Some(content) = delta.get("content").and_then(|c| c.as_str()) {
                                if !content.is_empty() {
                                    // Staged output is committed only when the step
                                    // succeeds, so an abandoned attempt leaves no text.
                                    if !post_content_recovery {
                                        // Publish any held Codex summary before the first text.
                                        if !staged.is_empty() {
                                            flush_staged(&self.event_tx, &mut staged).await;
                                        }
                                        full_text.push_str(content);
                                    }
                                    emit_or_stage(
                                        &self.event_tx,
                                        &mut staged,
                                        false,
                                        content,
                                        post_content_recovery,
                                    )
                                    .await;
                                    match &assistant_content {
                                        None => {
                                            assistant_content =
                                                Some(OpenAIContent::Text(content.to_string()));
                                        }
                                        Some(OpenAIContent::Text(existing)) => {
                                            assistant_content = Some(OpenAIContent::Text(format!(
                                                "{}{}",
                                                existing, content
                                            )));
                                        }
                                        Some(OpenAIContent::Multi(_)) => {}
                                    }
                                }
                            }

                            if let Some(tool_calls_arr) =
                                delta.get("tool_calls").and_then(|tc| tc.as_array())
                            {
                                has_tool_calls = true;
                                for tc_delta in tool_calls_arr {
                                    let index =
                                        tc_delta.get("index").and_then(|i| i.as_u64()).unwrap_or(0)
                                            as usize;

                                    let entry =
                                        openai_tool_args.entry(index).or_insert_with(|| {
                                            (String::new(), String::new(), String::new())
                                        });

                                    if let Some(id) = tc_delta.get("id").and_then(|i| i.as_str()) {
                                        entry.0 = id.to_string();
                                    }
                                    if let Some(func) = tc_delta.get("function") {
                                        if let Some(name) =
                                            func.get("name").and_then(|n| n.as_str())
                                        {
                                            merge_tool_call_name(&mut entry.1, name);
                                        }
                                        if let Some(args) =
                                            func.get("arguments").and_then(|a| a.as_str())
                                        {
                                            if guard.delta(index as u64, args).is_err() {
                                                runaway = true;
                                                break 'read;
                                            }
                                            entry.2.push_str(args);
                                        }
                                    }
                                }
                            }

                            if let Some(finish) =
                                choice.get("finish_reason").and_then(|f| f.as_str())
                            {
                                if finish != "tool_calls" {
                                    state.stop_reason = Some(finish.to_string());
                                    let _ = self
                                        .event_tx
                                        .send(EngineEvent::MessageDelta {
                                            stop_reason: Some(finish.to_string()),
                                        })
                                        .await;
                                }
                            }
                        }
                    }
                }

                drop(stream);
                let interrupted = self.event_tx.is_closed();
                // Commit this attempt's staged text once, before any tool can run or
                // the step finishes. An explicit cancellation discards it instead.
                if interrupted {
                    staged.clear();
                } else {
                    full_text.push_str(&flush_staged(&self.event_tx, &mut staged).await);
                }
                if runaway {
                    if !self
                        .recover_tool_json(request_trace, &mut state, round.can_continue)
                        .await?
                    {
                        return Ok(Break((full_text, Some("stream_error".into()))));
                    }
                    // Do not forward provider_content: it may contain native calls
                    // with no matching results. Retain only delivered prose.
                    if let Some(content) = assistant_content {
                        conversation_messages.push(OpenAIMessage {
                            role: "assistant".into(),
                            content,
                            tool_calls: None,
                            tool_call_id: None,
                            reasoning_content: None,
                            provider_content: None,
                        });
                    }
                    conversation_messages.push(OpenAIMessage {
                        role: "user".into(),
                        content: OpenAIContent::Text(tool_json::RESUME.into()),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: None,
                        provider_content: None,
                    });
                    return Ok(state.resume(self, conversation_messages, full_text));
                }
                // The observation is per response: reasoning, tool deltas and an
                // adapter's content-start marker all count, while turn-wide text
                // and already assembled tool calls do not.
                let content_observed = request_trace.first_content_observed();
                let mut snapshot = request_trace.finish_observed(
                    if interrupted {
                        "interrupted"
                    } else {
                        "completed"
                    },
                    None,
                    http_attempts.attempts(),
                    http_attempts.status(),
                );
                // A stream that stopped without a completion marker is a stream
                // failure. The send layer knows the real HTTP attempt count.
                let stream_failure =
                    (!interrupted && snapshot["status"] == "stream_error").then(|| {
                        crate::performance::RequestFailure::stream_incomplete(
                            http_attempts.attempts(),
                            http_attempts.status(),
                            content_observed,
                        )
                    });
                if let Some(failure) = &stream_failure {
                    snapshot["failure"] = failure.as_json();
                    snapshot["error"] = json!(failure.diagnostic());
                }
                if let Some(capture) = &context_capture.suggestion {
                    capture.finish(
                        &snapshot,
                        &self.provider,
                        &self.openai_client.request_options,
                    );
                }
                let response_status = snapshot["status"]
                    .as_str()
                    .unwrap_or("interrupted")
                    .to_string();
                let response_error = snapshot["error"]
                    .as_str()
                    .unwrap_or("Model response ended before completion")
                    .to_string();
                if response_status == "completed" {
                    self.record_request_usage(&mut snapshot, &request_messages);
                    self.retain_replay_snapshot(&snapshot);
                }
                step_request_id = snapshot["id"].as_str().map(str::to_owned);
                let _ = self
                    .event_tx
                    .send(EngineEvent::RequestSnapshot(snapshot))
                    .await;
                // A response cut off by the output limit is "incomplete" in the
                // trace; continue it below instead of ending the turn.
                let continue_cut_off = response_status == "incomplete"
                    && state.stop_reason.as_deref() == Some("length")
                    && can_continue;
                if response_status != "completed" && !continue_cut_off {
                    let _ = self.event_tx.send(EngineEvent::Error(response_error)).await;
                    return Ok(Break((full_text, Some(response_status))));
                }
                self.acknowledge_model_inputs()?;
                break 'attempt;
            }
            if connection_interrupted
                || (state.stop_reason.as_deref() == Some("length") && can_continue)
            {
                state.output_recoveries += 1;
                // Cut-off tool arguments are dropped unrun; keep the visible text.
                if assistant_content.as_ref().is_some_and(
                    |content| !matches!(content, OpenAIContent::Text(text) if text.is_empty()),
                ) {
                    conversation_messages.push(OpenAIMessage {
                        role: "assistant".into(),
                        content: assistant_content.unwrap_or(OpenAIContent::Text(String::new())),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: assistant_reasoning,
                        provider_content: assistant_provider_content,
                    });
                }
                let resume = if connection_interrupted {
                    "The connection expired mid-response. Continue from where you stopped without repeating delivered text. Tool calls in the interrupted response did not run.".to_owned()
                } else {
                    let _ = self
                        .event_tx
                        .send(output_limit_notice(
                            self.max_tokens,
                            state.output_recoveries,
                        ))
                        .await;
                    output_limit_resume(self.max_tokens)
                };
                conversation_messages.push(OpenAIMessage {
                    role: "user".into(),
                    content: OpenAIContent::Text(resume),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                    provider_content: None,
                });
                state.stop_reason = None;
                return Ok(state.resume(self, conversation_messages, full_text));
            }
            if has_tool_calls {
                let mut indices: Vec<usize> = openai_tool_args.keys().copied().collect();
                indices.sort();

                let mut pending_tool_calls: Vec<PendingToolCall> = Vec::new();
                let mut response_tool_ids = std::collections::HashSet::new();
                let mut provider_id_pairs: Vec<(String, String)> = Vec::new();

                for idx in &indices {
                    let (raw_id, name, args_str) = &openai_tool_args[idx];
                    let name = unqualified_tool_name(name);
                    let provider_id = canonical_provider_id(
                        raw_id,
                        &mut response_tool_ids,
                        pending_tool_calls.len(),
                    );
                    provider_id_pairs.push((raw_id.clone(), provider_id.clone()));
                    let invocation = self.next_invocation_id();
                    let input: Value = serde_json::from_str(args_str).unwrap_or_else(|_| {
                        recover_malformed_tool_input(name, args_str).unwrap_or(Value::Null)
                    });

                    let _ = self
                        .event_tx
                        .send(EngineEvent::ToolUseStart {
                            tool_use_id: invocation.clone(),
                            tool_name: name.to_owned(),
                            tool_input: crate::tools::bash_credentials::display_input(
                                name, input.clone(),
                            ),
                            text_before: full_text.clone(),
                            display_title: self.task_display_title(name, &input).await,
                        })
                        .await;
                    if let Some(request_id) = step_request_id.clone() {
                        let _ = self
                            .event_tx
                            .send(EngineEvent::ToolCallRequestLink {
                                tool_use_id: invocation.clone(),
                                request_id,
                                provider_call_id: provider_id.clone(),
                            })
                            .await;
                    }

                    let concurrent = self.is_concurrency_safe(name, &input);

                    assistant_tool_calls.push(
                        crate::native_engine::openai_client::OpenAIToolCall {
                            id: provider_id.clone(),
                            call_type: "function".to_string(),
                            function: crate::native_engine::openai_client::FunctionCall {
                                name: name.to_owned(),
                                arguments: args_str.clone(),
                            },
                        },
                    );

                    pending_tool_calls.push(PendingToolCall {
                        provider_id,
                        id: invocation,
                        name: name.to_owned(),
                        input,
                        concurrent,
                    });
                }
                // Responses replays these native items instead of tool_calls;
                // keep their call ids identical to the outgoing tool results.
                if let Some(native) = assistant_provider_content.as_mut() {
                    canonicalize_native_call_ids(native, &provider_id_pairs);
                }

                let mut tool_results: Vec<OpenAIMessage> = Vec::new();
                let mut tool_images = Vec::new();
                let mut switched_cwd: Option<String> = None;
                let mut foreground_sleep_detected = false;
                let mut inline_python_calls = 0usize;
                let mut wrapped_powershell_calls = 0usize;
                let mut standalone_grep_calls = 0usize;
                let mut db_cli_tool: Option<&'static str> = None;
                let mut single_file_read_calls = 0usize;
                let mut single_hunk_edit_targets: Vec<String> = Vec::new();
                let mut called_todo_write = false;
                if pending_tool_calls
                    .iter()
                    .any(|t| t.name.as_str() == "ExitPlanMode")
                {
                    for call in &mut pending_tool_calls {
                        call.concurrent = false;
                    }
                }

                let shell_turn = ShellTurn::of(&pending_tool_calls, || self.read_alternatives());
                let mut missing_playwright_urls: Vec<String> = Vec::new();
                self.bash_coaching.observe_grep_turn(&pending_tool_calls);
                if let Ok(mut slot) = self.shell_redundant_cd.lock() {
                    *slot = None;
                }
                let turn_cwd_guard = self.begin_turn_shell_cwd_batch(&pending_tool_calls);
                for batch in tool_batches(&pending_tool_calls) {
                    let results = self.execute_tool_batch(batch).await;
                    for (tc, (actual_input, output_str, is_error)) in batch.iter().zip(results) {
                        for call in &mut assistant_tool_calls {
                            if call.id == tc.provider_id {
                                call.function.arguments = actual_input.to_string();
                            }
                        }
                        self.retain_replay_tool(
                            tc,
                            &actual_input,
                            &output_str,
                            is_error,
                            step_request_id.as_deref(),
                        );
                        let mcp = self.mcp_outputs.remove(&tc.id);
                        let mcp =
                            self.finish_mcp_output(&tc.id, &tc.name, &actual_input, &output_str, is_error, mcp)?;
                        if !is_error {
                            if let Some(manager) = &self.permission_manager {
                                manager.record_tool_success(self.conv_id.as_deref().unwrap_or(""));
                            }
                        }
                        if let Some(content) = &mcp {
                            if content.model_content.is_some() {
                                self.projected_results
                                    .record(&tc.provider_id, &json!(content.openai_text()));
                            }
                            tool_images.extend(content.openai_images(&tc.id));
                        }
                        let compacted = match mcp {
                            Some(value) => value.openai_text(),
                            None => {
                                self.completed_model_text(tc, &actual_input, &output_str, is_error)?
                            }
                        };
                        if !is_error && is_todo_write_call(&tc.name, &actual_input) {
                            called_todo_write = true;
                        }
                        if is_single_file_read_call(&tc.name, &actual_input) {
                            single_file_read_calls += 1;
                        }
                        if let Some(target) = single_hunk_edit_target(&tc.name, &actual_input) {
                            single_hunk_edit_targets.push(target);
                        }
                        if is_foreground_bash_call(&tc.name, &actual_input) {
                            if !is_error {
                                if let Some(cwd) = extract_switched_cwd(&output_str) {
                                    switched_cwd = Some(cwd);
                                }
                            }
                            if let Some(command) = actual_input["command"].as_str() {
                                if has_foreground_sleep_command(command) {
                                    foreground_sleep_detected = true;
                                }
                                if is_standalone_inline_python_command(command) {
                                    inline_python_calls += 1;
                                }
                                if is_standalone_inline_node_command(command)
                                    && self.node_tool_available_or_loadable()
                                {
                                    self.bash_coaching.observe_inline_node();
                                }
                                if has_wrapped_powershell_command(&actual_input, command) {
                                    wrapped_powershell_calls += 1;
                                }
                                if has_nested_powershell_command(&actual_input, command) {
                                    self.bash_coaching.observe_nested_powershell();
                                }
                                if has_redundant_powershell_utf8_prefix(command) {
                                    self.bash_coaching.observe_redundant_powershell_utf8();
                                }
                                if is_standalone_grep_command(command) {
                                    standalone_grep_calls += 1;
                                }
                                if db_cli_tool.is_none() {
                                    db_cli_tool = detect_standalone_db_cli_tool(command);
                                }
                            }
                        }
                        if tc.name == "WebFetch"
                            && is_error
                            && output_str
                                .contains(crate::tools::web_playwright::MISSING_PLAYWRIGHT_MARKER)
                        {
                            let url = actual_input["url"]
                                .as_str()
                                .map(str::trim)
                                .filter(|u| !u.is_empty())
                                .unwrap_or_default();
                            if !url.is_empty() && !missing_playwright_urls.iter().any(|u| u == url)
                            {
                                missing_playwright_urls.push(url.to_owned());
                            }
                        }
                        let _ = self
                            .event_tx
                            .send(EngineEvent::ToolUseDone {
                                tool_use_id: tc.id.clone(),
                                tool_name: tc.name.clone(),
                                tool_input: actual_input,
                                output: output_str.clone(),
                                is_error,
                            })
                            .await;
                        tool_results.push(OpenAIMessage {
                            role: "tool".to_string(),
                            content: OpenAIContent::Text(compacted),
                            tool_calls: None,
                            tool_call_id: Some(tc.provider_id.clone()),
                            reasoning_content: None,
                            provider_content: None,
                        });
                    }
                }
                if let Some(guard) = turn_cwd_guard {
                    guard.commit();
                }
                self.ensure_permission_continuation()?;

                conversation_messages.push(OpenAIMessage {
                    role: "assistant".to_string(),
                    content: assistant_content.unwrap_or(OpenAIContent::Text(String::new())),
                    tool_calls: Some(assistant_tool_calls),
                    tool_call_id: None,
                    reasoning_content: assistant_reasoning,
                    provider_content: assistant_provider_content,
                });

                conversation_messages.extend(tool_results);
                if !tool_images.is_empty() {
                    conversation_messages.push(OpenAIMessage {
                        role: "user".into(),
                        content: serde_json::from_value(json!(tool_images))?,
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: None,
                        provider_content: None,
                    });
                }
                // Reminders follow the images, here and in every later rebuild.
                self.anchor_response(step_request_id.as_deref(), conversation_messages.len());
                let python_available =
                    inline_python_calls > 0 && self.python_tool_available_or_loadable();
                let grep_available =
                    standalone_grep_calls > 0 && self.grep_tool_available_or_loadable();
                let db_cli_tool =
                    db_cli_tool.filter(|tool| self.tool_available_or_loadable(tool));
                let redundant_cd_cwd = self
                    .shell_redundant_cd
                    .lock()
                    .ok()
                    .and_then(|mut slot| slot.take());
                self.bash_coaching.observe_shell_turn(shell_turn);
                let missing_path = self.bash_coaching.has_missing_path_notice();
                if let Some(reminder) = self.bash_coaching.build_turn_reminder(
                    redundant_cd_cwd.as_deref(),
                    foreground_sleep_detected,
                    inline_python_calls,
                    python_available,
                    wrapped_powershell_calls,
                    standalone_grep_calls,
                    grep_available,
                    single_file_read_calls,
                    &single_hunk_edit_targets,
                    db_cli_tool,
                ).filter(|_| missing_path || !self.recovery.has_feedback()) {
                    self.push_openai_reminder(&mut conversation_messages, reminder);
                }
                if let Some(reminder) = self
                    .build_stale_todo_turn_reminder(called_todo_write)
                    .await
                {
                    self.push_openai_reminder(&mut conversation_messages, reminder);
                }
                if !missing_playwright_urls.is_empty() {
                    self.push_openai_reminder(
                        &mut conversation_messages,
                        crate::tools::web_playwright::missing_playwright_reminder(
                            &missing_playwright_urls,
                        ),
                    );
                }
                if let Some(cwd) = switched_cwd.as_deref() {
                    if is_deepseek_v4_1_model(&self.provider.model.id) {
                        self.push_openai_reminder(
                            &mut conversation_messages,
                            build_cwd_switch_reminder(cwd),
                        );
                    }
                }
                state.after_tools = true;
                if self.requested_compaction.is_some()
                    && Box::pin(self.compact_after_tools(
                        gate,
                        &mut full_text,
                        &mut conversation_messages,
                        Self::render_openai_rows,
                    ))
                    .await?
                {
                    return Ok(Break((full_text, Some("interrupted".into()))));
                }
                if self.pending_plan_reset.is_some() {
                    self.retain_in_flight_additions(&conversation_messages)?;
                }
                if let Some(boundary_id) = self.restore_plan_boundary()? {
                    state.after_tools = false;
                    conversation_messages = self.build_openai_messages()?;
                    full_text.clear();
                    self.publish_context_reset(boundary_id, ContextResetReason::PlanApproval)
                        .await?;
                }
                if self.take_stay_here()? {
                    if self.finish_deferred_steers(round.can_continue).await? {
                        self.publish_input_segment_rollover(&mut full_text).await?;
                        self.reload_session_history()?;
                        conversation_messages = self.build_openai_messages()?;
                        return Ok(state.resume(self, conversation_messages, full_text));
                    }
                    return Ok(Break((full_text, Some("end_turn".into()))));
                }
            } else {
                let can_continue = round.can_continue;
                let queued = self.finish_deferred_steers(can_continue).await?;
                let peers = can_continue && !self.drain_peer_messages()?.is_empty();
                if queued || peers {
                    self.publish_input_segment_rollover(&mut full_text).await?;
                    self.reload_session_history()?;
                    conversation_messages = self.build_openai_messages()?;
                    return Ok(state.resume(self, conversation_messages, full_text));
                }
                let report = can_continue.then(|| &full_text[round_text_start..]);
                let handover = match report {
                    Some(report) => self.operator_handover(Some(report)).await?,
                    None => None,
                };
                if let Some(reminder) =
                    handover.or_else(|| report.and_then(|_| self.deploy_record_reminder()))
                {
                    conversation_messages.push(OpenAIMessage {
                        role: "assistant".into(),
                        content: assistant_content.unwrap_or(OpenAIContent::Text(String::new())),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: assistant_reasoning,
                        provider_content: assistant_provider_content,
                    });
                    self.anchor_response(step_request_id.as_deref(), conversation_messages.len());
                    self.push_openai_reminder(&mut conversation_messages, reminder);
                    state.stop_reason = None;
                    return Ok(state.resume(self, conversation_messages, full_text));
                }
                if let Some(follow_up) = self.stop_hook(&full_text[round_text_start..]).await? {
                    anyhow::ensure!(
                        round.can_continue,
                        "Stop hook requested continuation after the tool iteration limit"
                    );
                    conversation_messages.push(OpenAIMessage {
                        role: "assistant".into(),
                        content: assistant_content.unwrap_or(OpenAIContent::Text(String::new())),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: assistant_reasoning,
                        provider_content: assistant_provider_content,
                    });
                    conversation_messages.push(OpenAIMessage {
                        role: "user".into(),
                        content: OpenAIContent::Text(follow_up),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: None,
                        provider_content: None,
                    });
                    return Ok(state.resume(self, conversation_messages, full_text));
                }
                return Ok(Break((full_text, state.stop_reason)));
            }

            if let Some(handover) = self.operator_handover(None).await? {
                self.push_openai_reminder(&mut conversation_messages, handover);
            }

            Ok(state.resume(self, conversation_messages, full_text))
        })
    }
}
