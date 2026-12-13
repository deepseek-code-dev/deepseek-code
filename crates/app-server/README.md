# deepseek-code-app-server

Serve a Codex-compatible JSONL connection over Tokio streams. The server owns threads, turns, streaming items and approval requests. Supply a [headless engine](../headless/README.md); no `dcl` process or stdio is required.

```rust
use deepseek_code_app_server::{headless::Engine, serve, Options};

async fn connect(engine: impl Engine, stream: tokio::io::DuplexStream) -> anyhow::Result<()> {
    let (input, output) = tokio::io::split(stream);
    serve(engine, Options::default(), input, output).await
}
```

Run [a fake turn with approval](examples/embed_app_server.rs) with `cargo run -p deepseek-code-app-server --example embed_app_server`. Input EOF interrupts active turns and drains replies. The default host does not read local images; set `local_image` and `normalize_images` to apply your attachment policy.

Compatibility covers the [existing wire subset](../app-server-protocol/README.md). Rust interfaces follow the workspace version.
