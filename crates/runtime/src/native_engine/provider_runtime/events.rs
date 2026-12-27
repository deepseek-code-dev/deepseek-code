use crate::performance::RequestFailure;
use anyhow::Result;
use deepseek_code_provider_client::events::{self, ResponseFailed};
use serde_json::Value;

#[derive(Default)]
pub(super) struct State(events::State);

impl State {
    pub(super) fn convert(&mut self, api: &str, event: Value) -> Result<Vec<Value>> {
        self.0.convert(api, event).map_err(|error| {
            if let Some(failed) = error.downcast_ref::<ResponseFailed>() {
                RequestFailure::remote_event(&failed.0, None, None, false).into()
            } else {
                error
            }
        })
    }

    pub(super) fn complete(&self, api: &str) -> Option<Value> {
        self.0.complete(api)
    }

    pub(super) fn is_finished(&self) -> bool {
        self.0.is_finished()
    }

    pub(super) fn mark_finished(&mut self) {
        self.0.mark_finished();
    }
}
