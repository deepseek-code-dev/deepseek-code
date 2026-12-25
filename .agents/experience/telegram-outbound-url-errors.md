---
name: Telegram Bot API errors must not expose the request URL
description: A transport failure can expose a Telegram bot token through the URL attached to a reqwest error. The same risk applies to text and multipart sends.
---

## Symptom
An unreachable Telegram endpoint could include a credential-bearing URL in the notification failure. A malformed response could also be mistaken for successful delivery.

## Cause
The Bot API puts the credential in the path. Formatting the original reqwest error or echoing an untrusted response description can expose it. Generating a local ID for a missing message ID does not establish delivery.

## Fix
Share one response handler for text and attachment requests. Remove the URL from transport errors, use the operation, numeric status, error code and retry delay instead of raw bodies, and disable redirects. Require success from HTTP and the API plus a positive message ID. Do not retry an uncertain send.

## Verification
`cargo test --locked -j 1 -p deepseek-code-im --lib channels::telegram:: -- --test-threads=1` ran four tests. A loopback listener broke both types of request; neither error contained the fixture path. A local HTTP server also exercised refused, redirected, malformed and missing-ID responses, multipart field names, captions, topics and file limits. No real credentials were used.
