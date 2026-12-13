use anyhow::Result;
use deepseek_code_app_server::{
    headless::{Controls, Engine, Events, Stop, TurnEvent, TurnRequest, Verdict},
    protocol::{method, Request},
    serve,
};
use serde_json::{json, Value};
use tokio::{
    io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::oneshot,
};

struct Fake;

impl Engine for Fake {
    type Session = ();

    async fn turn(
        &self,
        _: &(),
        _: TurnRequest,
        events: Events,
        mut control: Controls,
    ) -> Result<Stop> {
        let (reply, decision) = oneshot::channel();
        let _ = events.send(TurnEvent::Permission {
            id: "tool".into(),
            name: "Bash".into(),
            input: json!({"command":"echo hello"}),
            reply,
        });
        tokio::select! {
            answer = decision => assert_eq!(answer?, Verdict::Once),
            _ = control.recv() => return Ok(Stop::Cancelled),
        }
        let _ = events.send(TurnEvent::ToolResult {
            id: "tool".into(),
            failed: false,
            output: "hello".into(),
        });
        Ok(Stop::EndTurn)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let (peer, client) = io::duplex(4096);
    let (read, write) = io::split(peer);
    let server = tokio::spawn(serve(Fake, Default::default(), read, write));
    let (read, mut write) = io::split(client);
    let mut lines = BufReader::new(read).lines();
    let start = json!(Request::new(10, method::THREAD_START, json!({})));
    write.write_all(format!("{start}\n").as_bytes()).await?;
    loop {
        let frame: Value = serde_json::from_str(&lines.next_line().await?.unwrap())?;
        if frame["id"] == 10 {
            let turn = json!(Request::new(
                11,
                method::TURN_START,
                json!({
                    "threadId":frame["result"]["thread"]["id"],"input":[{"type":"text","text":"go"}]
                })
            ));
            write.write_all(format!("{turn}\n").as_bytes()).await?;
        } else if frame["method"] == method::COMMAND_APPROVAL {
            let answer = json!({"id":frame["id"],"result":{"decision":"accept"}});
            write.write_all(format!("{answer}\n").as_bytes()).await?;
        } else if frame["method"] == method::TURN_COMPLETED {
            assert_eq!(frame["params"]["turn"]["status"], "completed");
            break;
        }
    }
    write.shutdown().await?;
    server.await?
}

#[test]
fn in_memory_approval() -> Result<()> {
    main()
}
