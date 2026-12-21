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

## DCL persistence and recovery

`dcl app-server` creates a native session at `thread/start`, even before the first prompt. Its `session.db` owns the editable queue, Git metadata, and shared message IDs. A fork does not copy queued work. Workers never drain this queue on their own.

Claiming a submission leaves it in storage until the worker commits the user message and its identity. A lost owner can be replaced on `thread/resume`; a failed launch pauses the queue. Check `thread/queue/list` and use `thread/queue/start` to retry. Local commands and executable skills without an ordinary input row are accepted before side effects. Acceptance is not a guarantee of completion: check the result before manually repeating a command after a crash.

**Upgrade:** Stop old servers and back up the entire data directory, including `state/locks`. The first new server migrates `data/app-server.sqlite3` once, leaving it as an offline backup. It skips records whose session ownership cannot be verified and reports their IDs on stderr. Do not run old and new servers together. To roll back, stop writers and restore the complete pre-upgrade snapshot with the old executable. Reconcile any work already run since the snapshot before resuming; restoring just the old queue can replay it.

**Scoped restore:** `dcl sessions export ID --output backup.jsonl` includes App Server state. With writers stopped, `dcl sessions restore-app-server ID backup.jsonl` restores missing App Server state only to the same existing session instance with matching native messages and delivery records. It rejects damaged exports and existing App Server settings. Imported pending work is paused for review. This does not recreate deleted sessions, restore other session data, or dispatch work.
