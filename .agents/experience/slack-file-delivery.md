---
name: Slack file sharing is not chat.postMessage
description: A successful Slack text login or binary upload does not establish that a file reached the intended conversation.
---

## Symptom
ImNotify refused Slack attachments, while a direct channel call with an attachment could send just the caption. Existing app manifests lacked the file scope.

## Cause
The text API cannot share a local file. A signed upload URL authorizes transfer of bytes only. Sharing needs a separate completion request, and the resulting file ID is not a message timestamp.

## Fix
Add `files:write` to bot scopes. Use form data for the upload slot, send bounded raw bytes without OAuth headers or redirects, then complete once with the exact conversation, optional parent timestamp and comment. Check for a matching file ID; do not log the signed URL or retry an uncertain share. Existing apps need reauthorization.

## Verification
`cargo test --offline --locked -j 1 -p deepseek-code-im --lib channels::slack:: -- --test-threads=1` covered the DM and thread requests, token separation, invalid targets and sizes, scope refusal, redirects, broken connection and mismatched completion on loopback. Real workspace delivery was not tested.
