# deepseek-code-headless

`Engine` is the common boundary between the two servers and a host. It has no CLI, process, database or provider dependency. A stateless engine needs only a session type and a turn handler:

```rust
use deepseek_code_headless::{Controls, Engine, Events, Stop, TurnEvent, TurnRequest};

struct Echo;
impl Engine for Echo {
    type Session = ();
    async fn turn(&self, _: &(), input: TurnRequest, events: Events, _: Controls)
        -> anyhow::Result<Stop>
    {
        let _ = events.send(TurnEvent::Text(input.content.to_string()));
        Ok(Stop::EndTurn)
    }
}
```

`TurnRequest` carries the session ID, whether to resume saved history, settings and first input. For a long turn, keep receiving `Control::Steer` and `Control::Cancel` even while waiting for a `Permission` reply. Stop sending events before returning. Implement `history` and `sessions` for replay and discovery; unsupported storage writes fail by default.

The Rust API follows the workspace version, not a separate stable ABI. [Run the fake engine](examples/engine.rs) with `cargo run -p deepseek-code-headless --example engine`.
