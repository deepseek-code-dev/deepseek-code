use anyhow::Result;
use deepseek_code_acp::{
    headless::{Controls, Engine, Events, Stop, TurnEvent, TurnRequest},
    serve,
};
use serde_json::{json, Value};
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Echo;

impl Engine for Echo {
    type Session = ();

    async fn turn(&self, _: &(), input: TurnRequest, events: Events, _: Controls) -> Result<Stop> {
        let _ = events.send(TurnEvent::Text(input.content.as_str().unwrap().into()));
        Ok(Stop::EndTurn)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let (peer, client) = io::duplex(4096);
    let (read, write) = io::split(peer);
    let server = tokio::spawn(serve(Echo, Default::default(), read, write));
    let (read, mut write) = io::split(client);
    let mut lines = BufReader::new(read).lines();
    let new = json!({"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":std::env::current_dir()?,"mcpServers":[]}});
    write.write_all(format!("{new}\n").as_bytes()).await?;
    let reply: Value = serde_json::from_str(&lines.next_line().await?.unwrap())?;
    let prompt = json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{
        "sessionId":reply["result"]["sessionId"],"prompt":[{"type":"text","text":"hello"}]
    }});
    write.write_all(format!("{prompt}\n").as_bytes()).await?;
    let update: Value = serde_json::from_str(&lines.next_line().await?.unwrap())?;
    assert_eq!(update["params"]["update"]["content"]["text"], "hello");
    let done: Value = serde_json::from_str(&lines.next_line().await?.unwrap())?;
    assert_eq!(done["result"]["stopReason"], "end_turn");
    write.shutdown().await?;
    server.await?
}

#[test]
fn in_memory_prompt() -> Result<()> {
    main()
}
