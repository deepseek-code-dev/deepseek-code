//! A human challenge belongs to the open task, not to one model iteration.
use super::*;

pub(super) const PAUSED: &str = "Browser paused for human verification. Leave the page open and ask the user to complete it. Do not retry or use another controller. Only after the user confirms, call Browser with code browserUse.resumeAfterVerification() alone.";
pub(super) const CHECK: &str = "browserUse.resumeAfterVerification()";

impl Backend {
    async fn sign_in_flags(&self, id: i64) -> Option<Value> {
        let look = json!({"code":include_str!("sign_in.js"),"args":{},"state":false,
            "timeoutMs":10_000,"sensitive":true});
        self.command(id, "run_script", look, Duration::from_secs(12))
            .await
            .ok()
            .filter(|page| page["ok"] == true)
    }

    // A failed look does not invalidate an already dispatched login.
    pub(super) async fn after_login(
        &self,
        root: &Path,
        session: &str,
        id: i64,
    ) -> Result<Option<String>> {
        let Some(page) = self.sign_in_flags(id).await else {
            return Ok(None);
        };
        if page["data"]["result"]["captcha"] == true {
            binding::set_waiting(root, session, self, id, true)
                .context("Login already dispatched. Cannot save human handoff; do not retry")?;
        }
        Ok(sign_in_state(&page))
    }

    // Check before startup, credential expansion or forwarding any caller script.
    pub(super) async fn handoff(
        &self,
        root: &Path,
        session: &str,
        input: &Value,
        binding: Option<&binding::Binding>,
    ) -> Result<Option<String>> {
        let check = input["code"].as_str().is_some_and(|s| s.trim() == CHECK);
        let Some((id, since)) = binding.and_then(|b| b.waiting_since.as_ref().map(|s| (b.id, s)))
        else {
            ensure!(!check, "No human verification is pending. No script sent.");
            return Ok(None);
        };
        ensure!(
            check
                && input.as_object().is_some_and(|o| o
                    .keys()
                    .all(|k| matches!(k.as_str(), "code" | "description")))
                && self.typed_message.as_ref().is_some_and(|msg| msg != since),
            "{PAUSED} No script sent."
        );
        // Consume the reply before I/O. A timeout or another challenge must not
        // become a model-driven poll loop, even if the executor is replaced.
        binding::set_waiting(root, session, self, id, true)?;
        if !self.task_active(id).await? {
            binding::set_waiting(root, session, self, id, false)?;
            anyhow::bail!("The paused task is no longer active. No page was opened. Verify the previous outcome before any new action; do not resubmit.");
        }
        let page = self.sign_in_flags(id).await.unwrap_or_default();
        let flags = &page["data"]["result"];
        ensure!(
            flags["stable"] == true && flags["captcha"] == false,
            "Could not confirm that the challenge cleared. {PAUSED}"
        );
        let state = sign_in_state(&page).context(PAUSED)?;
        binding::set_waiting(root, session, self, id, false)?;
        Ok(Some(format!(
            "{}\nVerification prompt no longer visible. Read-only check only; verify the outcome without resubmitting. {state}",
            bound(id)
        )))
    }
}
