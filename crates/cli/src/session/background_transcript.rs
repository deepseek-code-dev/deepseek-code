use super::*;

/// A live copy (request accounting or the streaming transcript) is best effort:
/// the turn's final `write_tx` persists the authoritative rows with retries, so a
/// busy or failed live write is logged and skipped instead of ending the turn.
pub(super) fn best_effort_live_write(what: &str, result: Result<()>) {
    if let Err(error) = result {
        tracing::warn!("Skipped live {what} write: {error:#}");
    }
}

/// Uses the turn's existing rows and IDs; only workers publish intermediate snapshots.
#[derive(Default)]
pub(super) struct BackgroundTranscript {
    pub(super) dirty: bool,
    /// Independent argument assembly for streaming deltas, kept out of the row
    /// so a late delta cannot rewrite a completed call's input.
    pub(super) arguments: std::collections::HashMap<String, String>,
    /// Nested ToolScript calls observed in this turn, keyed by occurrence.
    pub(super) origins: deepseek_code_core::services::tool_history::ToolOrigins,
    /// `tool_use_id -> (model_request_id, provider_call_id)` observed in this turn.
    pub(super) request_links: deepseek_code_core::services::tool_history::ToolRequestLinks,
    /// When each call's body ran. It arrives before the call's result.
    pub(super) durations: std::collections::HashMap<String, message_repo::ToolTiming>,
}

impl BackgroundTranscript {
    pub(super) fn observe(&mut self, event: &EngineEvent, tools: &mut Vec<message_repo::ToolCallRow>) {
        if let EngineEvent::ToolCallRequestLink {
            tool_use_id,
            request_id,
            provider_call_id,
        } = event
        {
            self.request_links.insert(
                tool_use_id.clone(),
                (request_id.clone(), Some(provider_call_id.clone())),
            );
            self.dirty = true;
            return;
        }
        if let EngineEvent::ToolBodyDuration {
            tool_use_id,
            started_at_ms,
            duration_ms,
        } = event
        {
            self.durations.insert(
                tool_use_id.clone(),
                message_repo::ToolTiming {
                    started_at_ms: Some(*started_at_ms),
                    duration_ms: *duration_ms,
                },
            );
            return;
        }
        if matches!(
            event,
            EngineEvent::Text(_) | EngineEvent::Thinking(_) | EngineEvent::MessageStop { .. }
        ) {
            self.dirty = true;
            return;
        }
        // The same projector the engine integration tests use, so the real CLI
        // path and the tests persist tool rows and ToolScript origins alike.
        if deepseek_code_core::services::tool_history::apply_event(
            tools,
            &mut self.origins,
            &mut self.arguments,
            event,
        ) {
            self.dirty = true;
        }
    }

    /// Called after the executor is joined and its final events are consumed.
    /// Missing output proves no result was reported, not that no effects ran.
    pub(super) fn finish_interrupted(&mut self, tools: &mut [message_repo::ToolCallRow]) {
        for tool in tools.iter_mut().filter(|tool| tool.output.is_none()) {
            tool.output = Some(message_repo::UNFINISHED_TOOL_RESULT.to_owned());
            tool.is_error = true;
            self.dirty = true;
        }
    }

    pub(super) fn flush(
        &mut self,
        history: &ExecutorHistory,
        assistant_id: &str,
        text: &str,
        thinking: &str,
        tools: &[message_repo::ToolCallRow],
    ) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        history.save_live_segment(
            assistant_id,
            SegmentUpdate {
                text: Some(text),
                thinking: Some(thinking),
                tools,
                origins: Some(&self.origins),
                request_links: Some(&self.request_links),
                durations: Some(&self.durations),
                ..Default::default()
            },
        )?;
        self.dirty = false;
        Ok(())
    }
}
