---
name: responses-websocket-schema-compression
description: Distinguish repeated Responses tools in captured incremental JSON from compressed WebSocket traffic on the proxy's upstream connection.
---

## Symptom
Even with `previous_response_id` and a short input delta, a DCL request recorded by java-llm-proxy still contains full tool definitions. The recorded JSON looks just as large after enabling compression.

## Cause
Input continuation, prompt caching and transport compression are independent. A proxy terminates two WebSockets; the extension handshake on one does not apply to the other. The recorded JSON is not a wire-size measurement.

## Fix
Keep the tool definitions intact. For the proxy-to-provider hop, negotiate `permessage-deflate` in the proxy's Netty Responses client, not the tio-boot inbound handshake. Verify the upstream 101 extension, then compare compressed frame payload lengths with the decoded UTF-8 lengths. If the extension is omitted, expect plain frames on that connection.

## Verification
`scripts/responses_websocket_test.py` in java-llm-proxy verified compressed and declined upgrades against a local server, including compressed replies, a reused connection, plain downstream frames and unchanged incremental tools. A separate loopback replay using only 19 DCL tool definitions and synthetic input reduced the second payload from 38,907 to 11,342 bytes. This does not establish production negotiation, token savings or a general compression ratio.
