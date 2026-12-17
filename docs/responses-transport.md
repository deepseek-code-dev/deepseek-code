# Responses transport in dcl

`/config responses-transport auto` (default) tries WebSocket for streaming main and subagent requests to `openai-responses` and `openai-codex-responses`. Set `/config responses-transport http` to use only HTTP. The same choice is available in the **Responses transport** row of `/config`. In `DATA_DIR/config/settings.json`, replace `"codexTransport": "http"` with `"responsesTransport": "http"`, or remove the old line for automatic selection. `DEEPSEEK_CODE_RESPONSES_TRANSPORT=auto|http` overrides the file.

Use the normal Responses base URL, including for a Responses proxy. Each session reuses its own socket for up to 55 minutes (five minutes idle). A matching input prefix sends only new items and `previous_response_id`. A new connection, resume in a new process, credential change or changed prefix sends full input. Buffered, auxiliary and compact requests remain HTTP. If a system forward proxy applies, dcl uses HTTP through it rather than opening a direct connection.

By default, dcl offers `permessage-deflate` on Responses WebSockets. If the server omits the extension from its `101` response, the connection stays open without compression. To opt out without forcing HTTP, set `"responsesWebSocketCompression": false` in `DATA_DIR/config/settings.json`. Changing this setting replaces the idle socket on the next request. The client uses compression level 1 and resets its outgoing dictionary for each message. The 64 MiB inbound message limit applies after decompression. A proxy negotiates its upstream connection separately.

An unavailable upgrade, close or silence before the first Responses event, or a proxy's initial `websocket_not_supported` error causes dcl to send the full request once over HTTP. The first-event budget is 5.25 seconds, including the upgrade. The process remembers missing support for 30 seconds per endpoint and model (up to 256 hints). Later requests can try again. A compatible proxy uses the client's transport upstream; it must decline before output instead of resending the request itself. Authentication, quota and model errors are not declines. Delivered output is not replayed.

For `openai-codex-responses`, dcl can also recover from a temporary disconnect or timeout during an HTTP or WebSocket response. With retries remaining, recovery depends on what the model has sent so far:

- **Reasoning only:** dcl discards the unfinished summary and retries the same step once per turn. Reconnecting uses the remaining attempts, not a fresh retry budget.
- **Partial answer:** dcl keeps the text already shown and asks the model to continue from it, subject to the turn and continuation limits. This does not apply to structured output.
- **Tool call started:** dcl does neither, even if it has received only a fragment of the arguments. This avoids repeating a tool action.

`--record-requests` saves the full logical request even for a delta. `dcl requests SESSION` shows the transport; `.meta.json` lists sends, bytes before WebSocket compression, incremental IDs and full-send reasons. Compression changes neither the tool definitions nor token usage. Recordings contain prompts and responses; keep them private.
