---
name: browser-human-verification-handoff
description: Browser retries a submission or loses its open page while waiting for a user to complete human verification.
---

## Symptom
After a verification prompt, another Browser call can submit again or close the page. A new executor can also forget that the user has not finished.

## Cause
The earlier result only told the model to wait. The binding stored no pause, and a notification could start another turn without user input.

## Fix
Persist the latest typed message ID on the original binding when visible page state or the fixed sign-in check identifies a challenge. Block scripts before startup and login dispatch. Consume each new typed reply before a fixed read-only check. Require stable observations with the prompt gone; never replay a submission or infer business success.

## Verification
`responses_browser_human_handoff_survives_cli_resume` uses two CLI processes and a mock backend. `live_owned_human_handoff` on an isolated dsb task rejects submit, close and automatic recheck, rejects an early confirmation and preserves the document, draft and submission count of one after confirmation. `browser_human_handoff_needs_a_new_typed_message_and_only_checks_state` rejects a task notification.
