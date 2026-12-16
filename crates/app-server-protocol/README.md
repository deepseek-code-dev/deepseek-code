# deepseek-code-app-server-protocol

Serde types, method names, error codes and version for the JSONL dialect spoken by `dcl app-server`. A client needs neither the server nor an async runtime:

```rust
use deepseek_code_app_server_protocol::{json, method, serde_json, Request};

let list = Request::new(1, method::THREAD_LIST, json!({}));
println!("{}", serde_json::to_string(&list).unwrap());
```

Read one `Message` per line or use `Response<InitializeResponse>` for a known result. Messages have no `jsonrpc` field. The compatibility target is the existing `dcl` wire format, not all Codex APIs. Payloads default to JSON so clients can tolerate new fields. `VERSION` identifies the workspace build, not a negotiated schema version.

[Minimal handshake client](examples/client.rs): `cargo test -p deepseek-code-app-server-protocol --example client`.
