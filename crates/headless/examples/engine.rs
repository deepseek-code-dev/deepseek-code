use anyhow::Result;
use deepseek_code_headless::{Control, Controls, Engine, Events, Stop, TurnEvent, TurnRequest};
use serde_json::json;
use tokio::sync::mpsc;

struct Fake;

impl Engine for Fake {
    type Session = ();

    async fn turn(
        &self,
        _: &(),
        input: TurnRequest,
        events: Events,
        mut control: Controls,
    ) -> Result<Stop> {
        let _ = events.send(TurnEvent::Text(input.content.to_string()));
        while let Some(command) = control.recv().await {
            match command {
                Control::Cancel => return Ok(Stop::Cancelled),
                Control::SetPermissionMode { reply, .. } => {
                    let _ = reply.send(Err(anyhow::anyhow!("unsupported")));
                }
                Control::Steer(value, _) => {
                    let _ = events.send(TurnEvent::Text(value.to_string()));
                }
            }
        }
        Ok(Stop::EndTurn)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let request = TurnRequest {
        session_id: "demo".into(),
        cwd: std::env::current_dir()?,
        resume: false,
        model: None,
        effort: None,
        permission_mode: None,
        durable_approvals: false,
        sandbox: None,
        content: json!("hello"),
        app_input: None,
        goal: None,
    };
    let (events, mut stream) = mpsc::unbounded_channel();
    let (tx, control) = mpsc::unbounded_channel();
    tx.send(Control::Steer(json!("more"), None))?;
    tx.send(Control::Cancel)?;
    assert_eq!(
        Fake.turn(&(), request, events, control).await?,
        Stop::Cancelled
    );
    for expected in ["hello", "more"] {
        assert!(
            matches!(stream.recv().await, Some(TurnEvent::Text(s)) if s == json!(expected).to_string())
        );
    }
    Ok(())
}

#[test]
fn steer_then_cancel() -> Result<()> {
    main()
}
