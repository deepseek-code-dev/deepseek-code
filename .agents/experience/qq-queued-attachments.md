---
name: Preserve pending QQ files across reply windows
description: When a QQ reply window has only one slot left, a file with a separate comment and the remainder of the pending queue must wait together.
---

## Symptom
After a new inbound message, a queued attachment could be reduced to its comment, or later notifications could disappear when the available replies ran out.

## Cause
The hub drains all matching notifications at once. It previously restored only the first rejected item and treated an unavailable file as optional. QQ uploads return a media reference, not a sent message, and sending the comment separately requires a second reply slot.

## Fix
Keep the attachment path, normalize bare private openids to `user:` when queueing and check the original file before sending. Check capacity before uploading and reserve the reply sequence numbers together after upload. On a confirmed window refusal restore the current and unattempted items as one batch with their original timestamps. Do not replay a file after a confirmed media receipt, even if the comment fails.

## Verification
`cargo test --offline --locked -j 1 -p deepseek-code-im --lib channels::qq::upload_tests:: -- --test-threads=1` selects the loopback cases. The queue case uses a missing file followed by three files across two inbound messages. It checks upload order, reply IDs, sequence numbers, original timestamps and the final empty queue. Separate cases distinguish quota refusals, missing receipts and failed comments. No real QQ delivery was tested.
