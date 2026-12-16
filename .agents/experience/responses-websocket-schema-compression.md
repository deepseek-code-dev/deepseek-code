---
name: responses-websocket-schema-compression
description: Distinguish repeated Responses tools in captured JSON from compressed traffic on each WebSocket hop, and measure CPU per request.
---

## Symptom
Even with `previous_response_id` and a short input delta, a DCL request recorded by java-llm-proxy still contains full tool definitions. The recorded JSON looks just as large after enabling compression.

## Cause
Input continuation, prompt caching and transport compression are independent. A proxy terminates two WebSockets; the extension handshake on one does not apply to the other. The recorded JSON is not a wire-size measurement.

## Fix
Keep the tool definitions intact. For the proxy-to-provider hop, negotiate `permessage-deflate` in the proxy's Netty Responses client, not the tio-boot inbound handshake. Verify the upstream 101 extension, then compare compressed frame payload lengths with the decoded UTF-8 lengths. If the extension is omitted, expect plain frames on that connection.

For the DCL-to-proxy hop, both the Responses client and the running proxy's bundled tio-boot server must support the extension. Check the downstream 101 and RSV1 separately. Compare against `responsesWebSocketCompression: false` on the same build, not `responsesTransport: http`, which also changes request history and framing. Measure each process's CPU time on warmed connections; wall time includes network waits.

When inspecting a raw 101, split each header on its first colon and trim the value. tio-boot writes the field value immediately after the colon, so a literal search for `: permessage-deflate` can incorrectly report no negotiation even when RSV1 is set.

## Verification
`scripts/responses_websocket_test.py` in java-llm-proxy verified compressed and declined upgrades against a local server, including compressed replies, a reused connection, plain downstream frames and unchanged incremental tools. A separate loopback replay using only 19 DCL tool definitions and synthetic input reduced the second payload from 38,907 to 11,342 bytes. This does not establish production negotiation, token savings or a general compression ratio.

In the 2026-12-14 downstream test, a real DCL process and a local tio-boot server exchanged compressed frames by default and plain frames after opt-out. The separate release benchmark in `../dev-support/deepseek-code/ws-cpu-20261214/` held 19 tools and synthetic input constant: 38,953 → 17,959 bytes per masked request frame. On Apple M2, the two processes together used about 0.198 ms extra CPU per exchange with a 95-byte reply. This includes framing, not TLS or proxy upstream work.

`two_hop.py` in the same directory checked all four combinations of downstream offer and upstream acceptance with a packaged proxy and local mock. Each used one socket per hop, preserved all 19 tools and the incremental Read output, and returned one final answer with no HTTP POST.
