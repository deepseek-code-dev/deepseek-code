//! Turning the saved history into request messages for each protocol.
use super::*;

mod goal;
pub(super) use goal::goal_update;
use goal::{host_message, GOAL_ANCHOR};

fn compact_now(percent: u64, used: u64, window: u64, limit: &str) -> String {
    format!("<system-reminder>\nEstimated context-window usage is now {percent}% ({used}/{window} tokens), reaching the {limit} compaction threshold.\n\nCall `CompactContext` once now. Set `keep` to a concise description of what compaction must preserve: the user's current goal and constraints, completed and pending work, key decisions, relevant file paths, verification results and unresolved failures, and the next steps.\n\nCompaction runs immediately after this tool batch. Continue the current task from the summary without waiting for user input. If the call fails or is refused, do not retry in a loop.\n</system-reminder>")
}

/// Follows a message the user typed while the model was working.
pub(in crate::native_engine) const MID_TURN_INPUT: &str = "<system-reminder>\nThe user sent the message above while you were still working on an earlier request. Unless it cancels or changes that request, do both: your reply must also answer the earlier request. The user sees only the text you write, so state anything you found but have not told them yet.\n</system-reminder>";

/// Old anchors name the final provider call, not a unique request. Prefer
/// the first batch ending in that ID. If the saved order changed, still
/// place the reminder at the end of the batch containing the result.
fn legacy_batch_ends(messages: &[Value]) -> HashMap<&str, usize> {
    let mut ends = HashMap::new();
    let mut fallback = HashMap::new();
    let mut batch = Vec::new();
    for (i, msg) in messages.iter().enumerate() {
        if msg["role"] == "tool" {
            batch.extend(msg["tool_call_id"].as_str());
            if messages
                .get(i + 1)
                .is_some_and(|next| next["role"] == "tool")
            {
                continue;
            }
        } else if let Some(blocks) = msg["content"].as_array() {
            batch.extend(
                blocks
                    .iter()
                    .filter(|block| block["type"] == "tool_result")
                    .filter_map(|block| block["tool_use_id"].as_str()),
            );
        }
        if let Some(last) = batch.pop() {
            ends.entry(last).or_insert(i);
        }
        for id in batch.drain(..) {
            fallback.entry(id).or_insert(i);
        }
    }
    fallback.extend(ends);
    fallback
}

/// An advisory states usage at its place in the history, so later turns repeat
/// it. An order to compact is only valid for the request that carries it.
pub(in crate::native_engine) enum UsageReminder {
    Advisory(String),
    CompactNow(String),
}

impl ToolLoopExecutor {
    /// Split before restoring archived ToolLoad results. Memory receipts, Git
    /// and invoked skills belong to a particular window, not the session.
    pub(in crate::native_engine) fn prepare_session_prefix(&mut self) -> Result<()> {
        use crate::db::session_store::{settings::DISPLAY, SessionAccess};

        if !self.session_prefix.is_empty() {
            return Ok(());
        }
        let parts = &mut self.session_reminders;
        let mut blocks = if self.session_system_rules.is_empty() {
            // Standalone executors can supply preclassified context directly.
            std::mem::take(&mut self.context_reminders)
        } else {
            let fixed = crate::prompt::SessionReminders {
                experience: parts.experience.take(),
                knowledge: parts.knowledge.take(),
                loadable_tools: parts.loadable_tools.take(),
                available_skills: parts.available_skills.take(),
                inline_skills: parts.inline_skills.take(),
                environment: parts.environment.take(),
                date: parts.date.take(),
                session_origin: parts.session_origin.take(),
                ..Default::default()
            };
            self.context_reminders = crate::prompt::first_message_reminders(parts.clone());
            crate::prompt::first_message_reminders(fixed)
        };
        if let Some(history) = &self.executor_history {
            let display = history.select_session(history.id())?.preference(DISPLAY)?;
            if display.unwrap_or_default().output_style == "concise" {
                blocks.push("<system-reminder>\nSkip the fluff. Get straight to the point.\n</system-reminder>".into());
            }
        }
        if blocks.is_empty() {
            return Ok(());
        }
        let content = if self.provider.provider.api_format == ApiFormat::Anthropic
            || super::super::provider_runtime::responses_api(&self.provider)
        {
            Value::Array(blocks.into_iter().map(|text| json!({"type":"text", "text":text})).collect())
        } else {
            Value::String(blocks.join("\n\n"))
        };
        self.session_prefix = vec![
            json!({"role":"user", "content":content}),
            json!({"role":"assistant", "content":crate::prompt::startup_context::GREETING}),
        ];
        Ok(())
    }

    /// Only the disposable send copy gets the example. In particular, never
    /// count its rows in durable_len, tool pairing or reminder anchors.
    pub(super) fn prepend_session_prefix<M: serde::de::DeserializeOwned>(
        &self,
        messages: &mut Vec<M>,
    ) -> Result<()> {
        let prefix = self.session_prefix.iter().map(serde::Deserialize::deserialize)
            .collect::<serde_json::Result<Vec<M>>>()?;
        messages.splice(..0, prefix);
        Ok(())
    }

    /// Binding is live session state, not part of the cached tool schema. A
    /// direct call reports it in the result; a resumed or compacted window,
    /// ToolLoad or a binding made by another controller may need a reminder.
    pub(super) fn browser_binding_reminder(
        &mut self,
        tools: &[crate::tools::ToolDefinition],
    ) -> Option<String> {
        use crate::tools::browser::{binding_hint, UNBOUND};
        if !tools.iter().any(|tool| tool.name == "Browser") {
            self.browser_binding = None;
            return None;
        }
        let root = crate::data_layout::data_root_of(self.search_config_path.as_deref()?)?;
        let hint = binding_hint(root, self.conv_id.as_deref()?, self.browser.as_ref());
        let previous = self
            .browser_binding
            .replace((self.context_boundary(), hint.clone()));
        if let Some((boundary, last)) = previous {
            if last == hint && (boundary == self.context_boundary_id || hint == UNBOUND) {
                return None;
            }
            // auto_history is the current tool batch before any mid-turn cut.
            // Never rely on those results once the boundary has changed.
            if boundary == self.context_boundary_id && self.batch_reports_binding(&hint) {
                return None;
            }
        } else if hint == UNBOUND && self.exposed_tools.is_none() {
            // The static definition already explains first use.
            return None;
        }
        Some(format!(
            "<system-reminder>\nBrowser: {hint}\n</system-reminder>"
        ))
    }

    /// The first request of a turn knows the binding that its history last
    /// reported, in a Browser result or a reminder.
    pub(super) fn recall_browser_binding<M: serde::Serialize>(&mut self, messages: &[M]) {
        if self.browser_binding.is_some() {
            return;
        }
        let Some(root) = self.search_config_path.as_deref().and_then(crate::data_layout::data_root_of) else {
            return;
        };
        let Some(session) = self.conv_id.as_deref() else {
            return;
        };
        let hint = crate::tools::browser::binding_hint(root, session, self.browser.as_ref());
        let last = messages.iter().rev().find_map(|message| {
            let row = serde_json::to_value(message).ok()?;
            crate::tools::browser::last_binding(&row, &hint)
        });
        if let Some(same) = last {
            let seen = if same { hint } else { String::new() };
            self.browser_binding = Some((self.context_boundary(), seen));
        }
    }

    fn batch_reports_binding(&self, hint: &str) -> bool {
        self.auto_history
            .iter()
            .rev()
            .take_while(|row| row["role"] != "assistant")
            .any(|row| {
                let reports = |text: &Value| text.as_str().is_some_and(|s| s.contains(hint));
                (row["role"] == "tool" && reports(&row["content"]))
                    || row["content"].as_array().is_some_and(|blocks| {
                        blocks.iter().any(|block| {
                            block["type"] == "tool_result" && reports(&block["content"])
                        })
                    })
            })
    }

    pub(in crate::native_engine) fn attach_turn_entry(
        &mut self,
        blocks: Vec<String>,
        skill: Option<crate::services::turn_context::InvokedSkill>,
    ) -> Result<()> {
        let Some(entry) = crate::services::turn_context::for_last(&self.messages, blocks) else {
            return Ok(());
        };
        let mut entry = crate::services::turn_context::Entry { skill, ..entry };
        // Repeated prompts and native boundaries can have identical text across cuts.
        if entry.skill.is_some() && entry.blocks.is_empty() {
            if let Some(id) = self
                .messages
                .iter()
                .rfind(|row| row["role"] == "user")
                .and_then(|row| row["id"].as_str().or_else(|| row["_delivery_id"].as_str()))
            {
                entry.key = format!("message:{id}");
                entry.occurrence = 0;
            }
        }
        let saved = match (
            self.search_config_path
                .as_deref()
                .and_then(crate::data_layout::data_root_of),
            self.conv_id.as_deref(),
        ) {
            (Some(root), Some(session)) => {
                crate::services::turn_context::save(root, session, &entry)
            }
            _ => Ok(()),
        };
        if entry.skill.is_some() && entry.blocks.is_empty() {
            entry.key = crate::services::turn_context::live_skill_key(&self.messages);
        }
        self.turn_context.push(entry);
        saved
    }

    /// Records reminders that a request carried after the row named by `key`,
    /// so every later rebuild of the window puts them back in that place.
    pub(super) fn record_anchored(&mut self, key: String, blocks: Vec<String>) {
        if blocks.is_empty() {
            return;
        }
        let entry = crate::services::turn_context::anchored(key, blocks);
        if let (Some(root), Some(session)) = (
            self.search_config_path
                .as_deref()
                .and_then(crate::data_layout::data_root_of),
            self.conv_id.as_deref(),
        ) {
            // A lost record only costs prompt-cache reuse on a later rebuild.
            if let Err(error) = crate::services::turn_context::save(root, session, &entry) {
                tracing::warn!("Could not record a turn reminder: {error:#}");
            }
        }
        self.turn_context.push(entry);
    }

    /// Marks the window's current last row as the place later reminders follow.
    pub(super) fn anchor_reminders(&mut self, key: Option<String>, window_len: usize) {
        self.reminder_anchor = key.map(|key| (key, window_len));
    }

    /// The anchor key while the window still ends at the anchored row.
    fn live_anchor(&self, window_len: usize) -> Option<String> {
        self.reminder_anchor
            .as_ref()
            .filter(|(_, len)| *len == window_len)
            .map(|(key, _)| key.clone())
    }

    /// Anchor after the answer or *all* its tool results. A provider call ID
    /// need only be unique within a single response, not across the session.
    pub(super) fn anchor_response(&mut self, request: Option<&str>, window_len: usize) {
        let key =
            request.map(|id| format!("{}{id}", crate::services::turn_context::AFTER_RESPONSE));
        self.anchor_reminders(key, window_len);
    }

    /// Sends a host reminder as its own user message and records it for replay.
    pub(super) fn push_openai_reminder(&mut self, window: &mut Vec<OpenAIMessage>, text: String) {
        let anchor = self.live_anchor(window.len());
        window.push(openai_user_text(text.clone()));
        if let Some(key) = anchor {
            self.reminder_anchor = Some((key.clone(), window.len()));
            self.record_anchored(key, vec![text]);
        }
    }

    /// Adds a host reminder to the trailing user message and records it for replay.
    pub(super) fn push_anthropic_reminder(
        &mut self,
        window: &mut Vec<AnthropicMessage>,
        text: String,
    ) {
        let anchor = self.live_anchor(window.len());
        append_anthropic_user_reminder(window, text.clone());
        if let Some(key) = anchor {
            self.reminder_anchor = Some((key.clone(), window.len()));
            self.record_anchored(key, vec![text]);
        }
    }

    /// Tells the model that the user's message arrived while it was working, so
    /// it finishes the earlier request too. Returns the position the note
    /// follows in `queued`. It is recorded here, before any rebuild, and a
    /// window rendered from saved history puts it back by itself.
    pub(super) fn note_mid_turn_input(
        &mut self,
        queued: &[crate::services::input_queue::DeliveredInput],
    ) -> Option<usize> {
        let index = queued
            .iter()
            .rposition(|input| input.prompt_origin.as_deref() == Some("typed"))?;
        if let Some(id) = &queued[index].message_id {
            self.record_anchored(
                format!("{}{id}", crate::services::turn_context::AFTER_MESSAGE),
                vec![MID_TURN_INPUT.into()],
            );
        }
        Some(index)
    }

    /// An input appended in place supersedes the previous tool/boundary anchor.
    /// Without a durable ID there is no safe row to replay a reminder after.
    pub(super) fn anchor_after_input(
        &mut self,
        input: Option<&crate::services::input_queue::DeliveredInput>,
        window_len: usize,
    ) {
        let key = input
            .and_then(|input| input.message_id.as_deref())
            .map(|id| format!("{}{id}", crate::services::turn_context::AFTER_MESSAGE));
        self.anchor_reminders(key, window_len);
    }

    /// The anchor for reminders sent at turn start: the last saved user message
    /// when the window was rendered from saved history and ends with it.
    pub(super) fn turn_start_anchor(&self) -> Option<String> {
        if self.in_flight_window.is_some() {
            return None;
        }
        crate::services::turn_context::user_anchor(&self.messages, self.messages.last()?)
    }

    /// Puts recorded reminders back after the rows they followed. `push` is the
    /// same operation the live loop used, so the rebuilt window matches the
    /// one already sent.
    fn replay_anchored<M>(
        &self,
        messages: &[Value],
        built: Vec<M>,
        goals: bool,
        push: impl Fn(&mut Vec<M>, String, bool),
    ) -> Vec<M> {
        use crate::services::turn_context::{
            user_anchor, AFTER_CALL, AFTER_DELIVERY, AFTER_MESSAGE, AFTER_RESPONSE,
        };
        if !self.turn_context.iter().any(|entry| {
            entry.key.starts_with(AFTER_CALL)
                || entry.key.starts_with(AFTER_RESPONSE)
                || entry.key.starts_with(AFTER_MESSAGE)
                || entry.key.starts_with(AFTER_DELIVERY)
                || (goals && entry.key.starts_with(GOAL_ANCHOR))
        }) {
            return built;
        }
        let mut anchors = HashMap::new();
        for (i, msg) in messages.iter().enumerate() {
            if let Some(id) = msg["_response_id"].as_str() {
                anchors.insert(format!("{AFTER_RESPONSE}{id}"), i);
            }
            if let Some(key) = user_anchor(messages, msg) {
                anchors.insert(key, i);
            }
        }
        // Resolve in record order when several keys land on the same row.
        let mut legacy = None;
        let mut after = HashMap::new();
        for (key, blocks, goal) in self.host_entries(goals) {
            let target = match key.strip_prefix(AFTER_CALL) {
                Some(id) => legacy
                    .get_or_insert_with(|| legacy_batch_ends(messages))
                    .get(id),
                None => anchors.get(key),
            };
            if let Some(&index) = target {
                after
                    .entry(index)
                    .or_insert_with(Vec::new)
                    .push((blocks, goal));
            }
        }
        let mut out = Vec::with_capacity(built.len());
        let mut rows = built.into_iter();
        for (i, msg) in messages.iter().enumerate() {
            // The encoders skip exactly these rows.
            let encoded = msg.get("role").and_then(Value::as_str).is_some()
                && msg
                    .get("content")
                    .is_some_and(|content| content.is_string() || content.is_array());
            if !encoded {
                continue;
            }
            let Some(row) = rows.next() else { break };
            out.push(row);
            for (blocks, goal) in after.remove(&i).into_iter().flatten() {
                for block in blocks {
                    push(&mut out, block.clone(), goal);
                }
            }
        }
        out.extend(rows);
        out
    }

    pub(super) fn context_usage_reminder(
        &self,
        tools: &[crate::tools::ToolDefinition],
    ) -> Option<UsageReminder> {
        use crate::db::session_store::{settings, SessionAccess};

        if self.requested_compaction.is_some() || !self.compaction_gate.may_start() {
            return None;
        }
        let (used, window) = self.context_usage?;
        if window == 0 || !self.compaction_requests_available() {
            return None;
        }
        if !tools.iter().any(|tool| tool.name == "CompactContext") {
            return None;
        }
        let history = self.session_search_storage()?;
        let prefs = history
            .select_session(history.id())
            .ok()?
            .preference(settings::PREFERENCES)
            .ok()?
            .unwrap_or_default();
        let threshold = prefs.compact_reminder_percent(window);
        let percent = used.saturating_mul(100) / window;
        if percent < u64::from(threshold) {
            let advisory = settings::default_compact_advisory_percent(window)?;
            if prefs.compact_reminder_percent.is_some()
                || percent < u64::from(advisory)
                || !self.compaction_gate.take_advisory()
            {
                return None;
            }
            return Some(UsageReminder::Advisory(format!(
                "<system-reminder>\nEstimated context-window usage is now {percent}% ({used}/{window} tokens).\n\n\
                 If the task is nearly complete, finish without compacting. If substantial work remains, consider calling `CompactContext` at a natural task boundary before usage reaches {threshold}%.\n</system-reminder>"
            )));
        }
        Some(UsageReminder::CompactNow(compact_now(
            percent,
            used,
            window,
            &format!("{threshold}%"),
        )))
    }

    pub(super) fn message_additions(&self, messages: &[Value]) -> Vec<MessageAdditions> {
        let mut additions = self.turn_additions(messages);
        if let Some(first) = messages.iter().position(|m| m["role"] == "user") {
            additions[first].0.splice(..0, self.context_reminders.iter().cloned());
        }
        additions
    }

    pub(super) fn turn_additions(&self, messages: &[Value]) -> Vec<MessageAdditions> {
        crate::services::turn_context::resolve(&self.turn_context, messages)
            .into_iter()
            .zip(messages)
            .map(|(after, message)| {
                let mut before = Vec::new();
                if let Some(id) = message["id"].as_str() {
                    let key = format!("before-message:{id}");
                    before.extend(crate::services::turn_context::anchored_blocks(&self.turn_context, &key).cloned());
                }
                (before, after)
            })
            .collect()
    }

    pub(super) fn task_additions(
        &self,
        messages: &[Value],
        native_cut: bool,
    ) -> Vec<MessageAdditions> {
        crate::services::turn_context::task_blocks(&self.turn_context, messages, native_cut)
            .into_iter()
            .map(|blocks| (Vec::new(), blocks))
            .collect()
    }

    pub(super) fn render_canonical_history<M>(
        &self,
        canonical: &[Value],
        encode: WireRowEncoder<M>,
    ) -> Result<RenderedHistory<M>> {
        // Saved turn context is keyed by the original content and its occurrence.
        let additions = self.message_additions(canonical);
        self.render_with_additions(canonical.to_vec(), additions, encode, false)
    }

    pub(super) fn render_with_additions<M>(
        &self,
        mut normalized: Vec<Value>,
        mut additions: Vec<MessageAdditions>,
        encode: WireRowEncoder<M>,
        for_compaction: bool,
    ) -> Result<RenderedHistory<M>> {
        self.render_history(&mut normalized)?;
        multimodal::normalize_rows(&mut normalized)?;
        if for_compaction {
            // A previous boundary's memory receipt is replaced at the new cut.
            // Keep the first real task's following hooks and skills.
            if let Some(first) = normalized.iter().position(|m| m["role"] == "user") {
                additions[first].0.clear();
            }
            self.prepare_compaction_rows(&mut normalized, &mut additions);
        }
        let wire_rows = encode(self, &normalized, &additions)?;
        Ok(RenderedHistory {
            normalized,
            wire_rows,
        })
    }

    pub(super) fn build_anthropic_messages(&self) -> Result<Vec<AnthropicMessage>> {
        if self.in_flight_window.is_some() {
            return Ok(self
                .messages
                .iter()
                .cloned()
                .map(serde_json::from_value)
                .collect::<serde_json::Result<_>>()?);
        }
        Ok(self
            .render_canonical_history(&self.messages, Self::render_anthropic_rows)?
            .wire_rows)
    }

    pub(super) fn render_anthropic_rows(
        &self,
        messages: &[Value],
        additions: &[MessageAdditions],
    ) -> Result<Vec<AnthropicMessage>> {
        let built = messages
            .iter()
            .enumerate()
            .filter_map(|(index, msg)| {
                let role = msg.get("role")?.as_str()?;
                let content = msg.get("content")?;

                let anthropic_content = if content.is_string() {
                    AnthropicContent::Text(content.as_str()?.to_string())
                } else if content.is_array() {
                    let blocks: Vec<ContentBlock> = content
                        .as_array()?
                        .iter()
                        .filter_map(|block| {
                            let block_type = block.get("type")?.as_str()?;
                            match block_type {
                                "text" => {
                                    let text = block.get("text")?.as_str()?.to_string();
                                    Some(ContentBlock::Text { text })
                                }
                                "image_url" => {
                                    let url = block.get("image_url")?.get("url")?.as_str()?;
                                    let (media_type, data) =
                                        url.strip_prefix("data:")?.split_once(";base64,")?;
                                    Some(ContentBlock::Image {
                                        source:
                                            crate::native_engine::anthropic_client::ImageSource {
                                                source_type: "base64".into(),
                                                media_type: media_type.into(),
                                                data: data.into(),
                                            },
                                    })
                                }
                                "image" => {
                                    let source = block.get("source")?;
                                    Some(ContentBlock::Image {
                                        source:
                                            crate::native_engine::anthropic_client::ImageSource {
                                                source_type: source
                                                    .get("type")?
                                                    .as_str()?
                                                    .to_string(),
                                                media_type: source
                                                    .get("media_type")?
                                                    .as_str()?
                                                    .to_string(),
                                                data: source.get("data")?.as_str()?.to_string(),
                                            },
                                    })
                                }
                                "tool_result" => Some(ContentBlock::ToolResult {
                                    tool_use_id: block.get("tool_use_id")?.as_str()?.to_string(),
                                    content: block.get("content")?.clone(),
                                    is_error: block.get("is_error").and_then(|v| v.as_bool()),
                                }),
                                "tool_use" => Some(ContentBlock::ToolUse {
                                    id: block.get("id")?.as_str()?.to_string(),
                                    name: block.get("name")?.as_str()?.to_string(),
                                    input: block.get("input")?.clone(),
                                }),
                                _ => None,
                            }
                        })
                        .collect();
                    AnthropicContent::Blocks(blocks)
                } else {
                    return None;
                };
                let (before, after) = &additions[index];
                let anthropic_content = if before.is_empty() && after.is_empty() {
                    anthropic_content
                } else {
                    // One text block per addition, around the message's own content.
                    let mut blocks: Vec<ContentBlock> = before
                        .iter()
                        .map(|text| ContentBlock::Text { text: text.clone() })
                        .collect();
                    match anthropic_content {
                        AnthropicContent::Text(text) => blocks.push(ContentBlock::Text { text }),
                        AnthropicContent::Blocks(rest) => blocks.extend(rest),
                    }
                    blocks.extend(
                        after
                            .iter()
                            .map(|text| ContentBlock::Text { text: text.clone() }),
                    );
                    AnthropicContent::Blocks(blocks)
                };

                Some(AnthropicMessage {
                    role: role.to_string(),
                    content: anthropic_content,
                })
            })
            .collect();
        Ok(self.replay_anchored(messages, built, false, |window, text, _| {
            append_anthropic_user_reminder(window, text)
        }))
    }

    pub(super) fn build_openai_messages(&self) -> Result<Vec<OpenAIMessage>> {
        if self.in_flight_window.is_some() {
            return Ok(self
                .messages
                .iter()
                .cloned()
                .map(serde_json::from_value)
                .collect::<serde_json::Result<_>>()?);
        }
        Ok(self
            .render_canonical_history(&self.messages, Self::render_openai_rows)?
            .wire_rows)
    }

    pub(super) fn render_openai_rows(
        &self,
        messages: &[Value],
        additions: &[MessageAdditions],
    ) -> Result<Vec<OpenAIMessage>> {
        // Responses accepts content arrays for user messages, so the stable
        // instruction blocks stay separate for caching. Chat Completions keeps
        // one string because several compatible servers reject arrays there.
        let separate_parts = super::super::provider_runtime::responses_api(&self.provider);

        let built: Vec<_> = messages
            .iter()
            .enumerate()
            .filter_map(|(index, msg)| {
                let role = msg.get("role")?.as_str()?;
                let content = msg.get("content")?;

                let openai_content = if content.is_string() {
                    OpenAIContent::Text(content.as_str()?.to_string())
                } else if content.is_array() {
                    let parts: Vec<crate::native_engine::openai_client::OpenAIContentPart> =
                        content
                            .as_array()?
                            .iter()
                            .filter_map(|part| {
                                let part_type = part.get("type")?.as_str()?;
                                match part_type {
                        "text" => {
                            Some(crate::native_engine::openai_client::OpenAIContentPart::Text {
                                text: part.get("text")?.as_str()?.to_string(),
                            })
                        }
                        "image_url" => {
                            let url_obj = part.get("image_url")?;
                            Some(crate::native_engine::openai_client::OpenAIContentPart::Image {
                                image_url: crate::native_engine::openai_client::ImageUrl {
                                    url: url_obj.get("url")?.as_str()?.to_string(),
                                },
                            })
                        }
                        _ => None,
                    }
                            })
                            .collect();
                    OpenAIContent::Multi(parts)
                } else {
                    return None;
                };
                let (before, after) = &additions[index];
                let openai_content = if before.is_empty() && after.is_empty() {
                    openai_content
                } else {
                    match openai_content {
                        // Responses keeps each instruction block, the user's text
                        // and each turn-context block as its own part.
                        OpenAIContent::Text(text) if separate_parts => {
                            let part = |text: &String| {
                                crate::native_engine::openai_client::OpenAIContentPart::Text {
                                    text: text.clone(),
                                }
                            };
                            OpenAIContent::Multi(
                                before
                                    .iter()
                                    .map(part)
                                    .chain([part(&text)])
                                    .chain(after.iter().map(part))
                                    .collect(),
                            )
                        }
                        // Plain-string content stays a string: some compatible
                        // servers accept only strings for user messages.
                        OpenAIContent::Text(text) => OpenAIContent::Text(
                            before
                                .iter()
                                .cloned()
                                .chain([text])
                                .chain(after.iter().cloned())
                                .collect::<Vec<_>>()
                                .join("\n\n"),
                        ),
                        OpenAIContent::Multi(rest) => {
                            let part = |text: &String| {
                                crate::native_engine::openai_client::OpenAIContentPart::Text {
                                    text: text.clone(),
                                }
                            };
                            OpenAIContent::Multi(
                                before
                                    .iter()
                                    .map(part)
                                    .chain(rest)
                                    .chain(after.iter().map(part))
                                    .collect(),
                            )
                        }
                    }
                };

                let tool_calls = msg
                    .get("tool_calls")
                    .and_then(|tc| serde_json::from_value(tc.clone()).ok());

                let tool_call_id = msg
                    .get("tool_call_id")
                    .and_then(|id| id.as_str())
                    .map(String::from);

                let reasoning_content = msg
                    .get("reasoning_content")
                    .and_then(|r| r.as_str())
                    .map(String::from);

                Some(OpenAIMessage {
                    role: role.to_string(),
                    content: openai_content,
                    tool_calls,
                    tool_call_id,
                    reasoning_content,
                    provider_content: msg.get("provider_content").cloned(),
                })
            })
            .collect();
        let goals = separate_parts && self.standalone_frontend;
        let mut built = self.replay_anchored(messages, built, goals, |window, text, goal| {
            window.push(host_message(text, goal))
        });
        // Responses replays the compact window verbatim and ignores the display
        // text of its boundary row. A compact-time session reminder goes before
        // the opaque window, without changing any provider-issued item.
        if let Some(native) = built
            .first()
            .and_then(|m| m.provider_content.as_ref())
            .filter(|v| v["compaction"] == true)
        {
            let has_git = messages
                .get(1)
                .is_some_and(|m| m["origin"] == "compaction_git");
            // The first row after the window, its Git row and its reminders.
            let mut next = 1 + usize::from(has_git);
            if let Some((at, reminders)) =
                project_memory_context::boundary_reminders(&additions[0].0, native)
            {
                // Keep the sealed Git row directly after the complete opaque window.
                let at = at + usize::from(at == 1 && has_git);
                built.insert(at, reminders);
                if at <= next {
                    next += 1;
                }
            }
            // A mid-turn compaction told the model to continue right after
            // this block; every later request repeats it there.
            if let Some(id) = messages[0]["id"].as_str() {
                let key = format!("{}{id}", crate::services::turn_context::AFTER_BOUNDARY);
                for (offset, (cue, goal)) in self.host_blocks(&key, goals).enumerate() {
                    built.insert(next + offset, host_message(cue, goal));
                }
            }
        }
        Ok(built)
    }
}

/// A plain user message carrying host text, as the live loop sends it.
pub(super) fn openai_user_text(text: String) -> OpenAIMessage {
    OpenAIMessage {
        role: "user".into(),
        content: OpenAIContent::Text(text),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        provider_content: None,
    }
}
