//! Goal changes are developer instructions, not user reminders. The session
//! store is authoritative; anchored updates only reproduce what was sent.
use super::*;

pub(super) const GOAL_ANCHOR: &str = "session-goal:";
const START: &str = "\nThe user explicitly set this session goal:\n";
const STOP: &str = "No session goal is active. Stop pursuing any earlier session goal. Follow the current request within existing permissions.";

pub(in crate::native_engine::tool_loop) fn goal_update(row: &OpenAIMessage) -> Option<&str> {
    let OpenAIContent::Text(text) = &row.content else {
        return None;
    };
    (row.role == "developer" && (text.starts_with(START) || text == STOP)).then_some(text.as_str())
}

pub(super) fn host_message(text: String, goal: bool) -> OpenAIMessage {
    let mut row = openai_user_text(text);
    if goal {
        row.role = "developer".into();
    }
    row
}

impl ToolLoopExecutor {
    pub(in crate::native_engine::tool_loop) fn session_goal_prompt(
        &self,
    ) -> Result<Option<String>> {
        let (true, Some(db), Some(id)) = (self.standalone_frontend, &self.goal_db, &self.conv_id)
        else {
            return Ok(None);
        };
        Ok(crate::services::session_goals::active(db, id)?
            .filter(|goal| goal.state == "active")
            .map(|goal| format!("{START}{}\nThis replaces any earlier session goal. Work toward it within existing permissions. Never claim completion without evidence.\n", goal.condition)))
    }

    /// Compare against the actual window: a cut can drop the previous update,
    /// and an opaque summary can retain an obsolete goal.
    pub(in crate::native_engine::tool_loop) fn goal_delta(
        &mut self,
        window: &[OpenAIMessage],
    ) -> Result<Option<OpenAIMessage>> {
        if !self.standalone_frontend
            || !crate::native_engine::provider_runtime::responses_api(&self.provider)
        {
            return Ok(None);
        }
        let previous = window.iter().rev().find_map(goal_update);
        let next = match self.session_goal_prompt()? {
            Some(prompt) => prompt,
            None => {
                let has_record = self
                    .turn_context
                    .iter()
                    .any(|e| e.key.starts_with(GOAL_ANCHOR));
                if previous.is_none() && !has_record {
                    return Ok(None);
                }
                STOP.into()
            }
        };
        if previous == Some(next.as_str()) {
            return Ok(None);
        }
        if let Some(key) = self.live_anchor(window.len()) {
            self.reminder_anchor = Some((key.clone(), window.len() + 1));
            self.record_anchored(format!("{GOAL_ANCHOR}{key}"), vec![next.clone()]);
        }
        Ok(Some(host_message(next, true)))
    }

    // Preserve ordering with other reminders on the same anchor. Only the
    // dedicated host key, never a match on user or tool text, grants the role.
    pub(super) fn host_entries(
        &self,
        goals: bool,
    ) -> impl Iterator<Item = (&str, &[String], bool)> {
        self.turn_context.iter().filter_map(move |entry| {
            let (key, goal) = match entry.key.strip_prefix(GOAL_ANCHOR) {
                Some(key) if goals => (key, true),
                Some(_) => return None,
                None => (entry.key.as_str(), false),
            };
            Some((key, entry.blocks.as_slice(), goal))
        })
    }

    pub(super) fn host_blocks<'a>(
        &'a self,
        key: &'a str,
        goals: bool,
    ) -> impl Iterator<Item = (String, bool)> + 'a {
        self.host_entries(goals)
            .filter(move |(anchor, _, _)| *anchor == key)
            .flat_map(|(_, blocks, goal)| blocks.iter().cloned().map(move |text| (text, goal)))
    }
}
