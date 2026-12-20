---
name: native-compaction-early-drop
description: Retry one early connection loss before a native compact response without retrying HTTP errors or duplicating usage.
---

## Symptom
An interrupted Responses compact POST immediately triggers text summarization, even when the gateway can return a native window on a fresh connection.

## Cause
The single-attempt budget treated a transport failure before headers like a rejected POST. Increasing the generic retry budget would also replay rate limits and server errors. Cloning a request with identity headers already set would record both sends as attempt 1.

## Fix
Retry only a transient connect or send failure with no HTTP status within 120 seconds of the first send. Build a fresh client without hidden retries, keep the logical request identity and side metrics, and generate headers inside the loop. Check status and read the body outside the loop.

## Verification
`native_retry_uses_window_after_one_drop` failed before the change. The four `native_compaction::native_retry_` tests passed with the local gateway: one drop then success, two drops then summary, 503 then summary, and a 600-second request timeout driven by the test clock. The recorded attempts share the request ID and use distinct attempt numbers.
