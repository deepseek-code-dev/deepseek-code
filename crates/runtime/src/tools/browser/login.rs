use super::*;
use crate::tools::login_links::{LoginLinks, OPEN};

// A ticket never expands in model-supplied JavaScript. Check again in the
// bound task in case the user navigated between the preflight and dispatch.
const NAVIGATE: &str = r#"if ((await page.evaluate(() => location.origin)) !== browserUse.args.origin) throw Error('Page changed');
await page.goto(browserUse.args.url, {waitUntil:'domcontentloaded'});"#;

impl Backend {
    pub(crate) async fn open_login_link(
        &self,
        root: &Path,
        session: &str,
        input: &Value,
        links: &LoginLinks,
    ) -> Result<String> {
        let args = &input["args"];
        ensure!(
            input["code"] == OPEN
                && input.as_object().is_some_and(|o| o
                    .keys()
                    .all(|k| matches!(k.as_str(), "code" | "description" | "args")))
                && args.as_object().is_some_and(|o| o.len() == 2),
            "Login link requires exactly browserUse.openLoginLink() with args {{origin,ref}}"
        );
        let origin = args["origin"].as_str().context("Missing login origin")?;
        let reference = args["ref"].as_str().context("Missing login reference")?;
        ensure!(
            matches!(
                reqwest::Url::parse(&self.base)?.host_str(),
                Some("localhost" | "127.0.0.1" | "[::1]")
            ),
            "Login requires local dsb"
        );
        let bound =
            binding::load(root, session, self, None)?.context("Open the sign-in page first")?;
        ensure!(bound.waiting_since.is_none(), "{}", handoff::PAUSED);
        let id = bound.id;
        ensure!(self.task_active(id).await?, "No active sign-in page");
        let look =
            json!({"code":ORIGIN_CHECK,"args":{},"state":false,"sensitive":true,"timeoutMs":5000});
        let page = self
            .command(id, "run_script", look, Duration::from_secs(7))
            .await
            .map_err(|_| anyhow::anyhow!("Cannot verify page origin; login link not used"))?;
        ensure!(
            page["ok"] == true && page["data"]["result"] == origin,
            "Open the authorized sign-in origin first; login link not used"
        );

        let url = links.take(origin, reference)?;
        let params = json!({"code":NAVIGATE,"args":{"origin":origin,"url":url},
            "state":false,"sensitive":true,"timeoutMs":30000});
        let reply = self
            .command(id, "run_script", params, Duration::from_secs(35))
            .await;
        if !reply.is_ok_and(|reply| reply["ok"] == true) {
            return Err(BrowserError {
                kind: Some(BrowserFailure::OutcomeUnknown),
                target: Some(BrowserTarget {
                    base: self.base.clone(),
                    session: session.to_owned(),
                    id,
                }),
                message: "Sign-in outcome unknown. Do not resubmit the link.".into(),
            }
            .into());
        }
        let state = self
            .after_login(root, session, id)
            .await?
            .unwrap_or_else(|| "Check the signed-in state without reading the URL.".into());
        Ok(format!("Login link opened once. {state}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn login_link_is_origin_bound_single_use_and_never_echoed() -> Result<()> {
        let (backend, calls) = super::super::tests::mock().await;
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let links = LoginLinks::default();
        let mut text = "https://example.test/magic-link#fake-only".to_owned();
        links.protect(&mut text);
        let ticket = text
            .split("ref=")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let input = json!({"code":OPEN,"args":{"origin":"https://example.test","ref":ticket}});
        assert!(backend
            .open_login_link(root, "other", &input, &links)
            .await
            .is_err());
        binding::bind(root, "session", &backend, Some(72))?;
        let mut invalid = input.clone();
        invalid["state"] = json!(true);
        assert!(backend
            .open_login_link(root, "session", &invalid, &links)
            .await
            .is_err());
        assert!(calls.lock().unwrap().is_empty());
        let mut wrong = input.clone();
        wrong["args"]["origin"] = json!("https://elsewhere.test");
        assert!(backend
            .open_login_link(root, "session", &wrong, &links)
            .await
            .is_err());
        let result = backend
            .open_login_link(root, "session", &input, &links)
            .await?;
        assert!(result.contains("verification code"));
        assert!(!result.contains("fake-only") && !result.contains("private"));
        assert!(backend
            .open_login_link(root, "session", &input, &links)
            .await
            .is_err());
        let calls = calls.lock().unwrap();
        let sent: Vec<_> = calls
            .iter()
            .filter(|c| c.to_string().contains("fake-only"))
            .collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["params"]["code"], NAVIGATE);
        assert!(calls
            .iter()
            .all(|c| c["params"]["sensitive"] == true && c["params"]["state"] == false));
        Ok(())
    }
}
