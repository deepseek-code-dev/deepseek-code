# deepseek-code-acp

Serve one Agent Client Protocol connection (JSON-RPC 2.0 over JSONL) with the same [headless engine](../headless/README.md) as app-server. Streams may be borrowed. No subprocess, stdio or CLI configuration is required.

```rust
use deepseek_code_acp::{headless::Engine, serve, Options};

async fn connect(engine: impl Engine, stream: tokio::io::DuplexStream) -> anyhow::Result<()> {
    let (input, output) = tokio::io::split(stream);
    serve(engine, Options::default(), input, output).await
}
```

Run [an in-memory echo session](examples/embed_acp.rs) with `cargo run -p deepseek-code-acp --example embed_acp`. Close the input to interrupt active prompts and drain replies.

The compatibility target is the ACP v1 subset advertised by `initialize` (text prompts, session list/load, tool permissions and cancellation). No new image or steering support is implied. The Rust API tracks the workspace version.
