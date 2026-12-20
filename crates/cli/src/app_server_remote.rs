//! A terminal attached to an existing thread. Never open the local store or
//! start a worker: the server owns the conversation, policy and running turn.
use crate::{
    app_server_transport::{connect, WebSocket},
    terminal::input::TerminalInput,
};
use anyhow::{bail, ensure, Context, Result};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{self, IsTerminal, Write},
};
use tokio_tungstenite::tungstenite::Message;

pub(crate) async fn run(endpoint: &str, auth_env: Option<&str>, thread: &str) -> Result<()> {
    ensure!(!thread.trim().is_empty(), "Missing thread ID");
    let mut socket = connect(endpoint, auth_env).await?;
    let mut input = TerminalInput::new();
    let result = session(&mut socket, &mut input, thread).await;
    // The sole terminal reader owns raw mode, including during an approval.
    input.dismiss_answer().await?;
    let _ = socket.close(None).await;
    result
}

#[derive(Default)]
struct Client {
    next_id: u64,
    pending: HashMap<u64, &'static str>,
    resumed: bool,
    turn: Option<String>,
    approvals: VecDeque<Value>,
    streamed: HashSet<String>,
    cancel_start: bool,
}

impl Client {
    fn request(&mut self, method: &'static str, params: Value) -> Value {
        self.next_id += 1;
        self.pending.insert(self.next_id, method);
        json!({"id": self.next_id, "method": method, "params": params})
    }

    fn starting(&self) -> bool {
        self.pending.values().any(|method| *method == "turn/start")
    }

    fn interrupt(&mut self, thread: &str) -> Option<Value> {
        if let Some(turn) = &self.turn {
            Some(self.request(
                "turn/interrupt",
                json!({"threadId": thread, "turnId": turn}),
            ))
        } else {
            self.cancel_start = self.starting();
            None
        }
    }

    fn answer(&mut self, text: &str, thread: &str) -> Option<Value> {
        if text == "/interrupt" {
            return self.interrupt(thread);
        }
        if let Some(request) = self.approvals.pop_front() {
            let decision = match text.to_ascii_lowercase().as_str() {
                "y" | "yes" => "accept",
                "session" => "acceptForSession",
                _ => "decline",
            };
            return Some(json!({"id": request["id"], "result": {"decision": decision}}));
        }
        if self.turn.is_some() || self.starting() {
            eprintln!("A turn is running. Use Ctrl+C to interrupt it, or /exit to detach.");
            return None;
        }
        match text {
            "" => None,
            "/history" => Some(self.request(
                "thread/read",
                json!({"threadId": thread, "includeTurns": true}),
            )),
            _ => Some(self.request(
                "turn/start",
                json!({"threadId": thread,
                "input": [{"type": "text", "text": text, "text_elements": []}]}),
            )),
        }
    }

    fn reply(&mut self, msg: &Value, thread: &str) -> Result<Vec<Value>> {
        let Some(method) = msg["id"].as_u64().and_then(|id| self.pending.remove(&id)) else {
            return Ok(vec![]);
        };
        if let Some(error) = msg["error"]["message"].as_str() {
            if !self.resumed {
                bail!("{method}: {}", clean(error));
            }
            if method == "turn/start" {
                self.cancel_start = false;
            }
            eprintln!("{method}: {}", clean(error));
            return Ok(vec![]);
        }
        let result = &msg["result"];
        match method {
            "initialize" => {
                return Ok(vec![
                    json!({"method": "initialized", "params": {}}),
                    self.request("thread/resume", json!({"threadId": thread})),
                ])
            }
            "thread/resume" | "thread/read" => {
                let snapshot = &result["thread"];
                ensure!(snapshot["id"] == thread, "Unexpected remote thread");
                if method == "thread/resume" {
                    self.resumed = true;
                    eprintln!(
                        "DCL · {} · /history · Ctrl+C to interrupt · /exit to detach",
                        clean(thread)
                    );
                }
                for turn in snapshot["turns"].as_array().into_iter().flatten() {
                    for item in turn["items"].as_array().into_iter().flatten() {
                        display_item(item);
                    }
                    if method == "thread/resume" && turn["status"] == "inProgress" {
                        self.turn = turn["id"].as_str().map(str::to_owned);
                    }
                }
            }
            "turn/start" => {
                self.turn = Some(
                    result["turn"]["id"]
                        .as_str()
                        .context("Missing turn ID")?
                        .into(),
                );
                if std::mem::take(&mut self.cancel_start) {
                    return Ok(self.interrupt(thread).into_iter().collect());
                }
            }
            _ => {}
        }
        Ok(vec![])
    }

    fn incoming(&mut self, msg: Value, thread: &str) -> Result<Vec<Value>> {
        let Some(method) = msg["method"].as_str() else {
            return self.reply(&msg, thread);
        };
        let p = &msg["params"];
        if p["threadId"].as_str().is_some_and(|id| id != thread) {
            return Ok(vec![]);
        }
        match method {
            "turn/started" => self.turn = p["turn"]["id"].as_str().map(str::to_owned),
            "item/started" if p["item"]["type"] == "fileChange" => {
                // The subsequent approval request has only a reason and item ID.
                for change in p["item"]["changes"].as_array().into_iter().flatten() {
                    let path = change["path"].as_str().unwrap_or_default();
                    let diff = change["diff"].as_str().unwrap_or_default();
                    eprint!("{}", clean(&format!("File: {path}\n{diff}\n")));
                }
            }
            "turn/completed" => {
                let turn = &p["turn"];
                if let Some(error) = turn["error"]["message"].as_str() {
                    eprintln!("Turn failed: {}", clean(error));
                } else if turn["status"] == "interrupted" {
                    eprintln!("Interrupted");
                }
                if self.turn.as_deref() == turn["id"].as_str() {
                    self.turn = None;
                    self.streamed.clear();
                    self.approvals.clear();
                }
            }
            "item/agentMessage/delta" => {
                let id = p["itemId"].as_str().unwrap_or_default();
                if self.streamed.insert(id.into()) {
                    print!("DCL: ");
                }
                print!("{}", clean(p["delta"].as_str().unwrap_or_default()));
                crate::terminal_output::stdout().flush()?;
            }
            "item/completed" => {
                let item = &p["item"];
                if item["type"] == "agentMessage"
                    && self
                        .streamed
                        .remove(item["id"].as_str().unwrap_or_default())
                {
                    print!("{}", clean("\n"));
                } else {
                    display_item(item);
                }
            }
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval"
                if msg.get("id").is_some() =>
            {
                self.approvals.push_back(msg);
            }
            "serverRequest/resolved" => self.approvals.retain(|r| r["id"] != p["requestId"]),
            "error" => eprintln!(
                "{}",
                clean(p["error"]["message"].as_str().unwrap_or("Remote error"))
            ),
            _ if msg.get("id").is_some() => {
                return Ok(vec![json!({"id": msg["id"],
                "error": {"code": -32601, "message": "Unsupported terminal request"}})])
            }
            _ => {}
        }
        Ok(vec![])
    }
}

// Remote content must never issue terminal control sequences.
fn clean(text: &str) -> String {
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    if crossterm::terminal::is_raw_mode_enabled().unwrap_or(false) {
        text.replace('\n', "\r\n")
    } else {
        text
    }
}

fn display_item(item: &Value) {
    match item["type"].as_str().unwrap_or_default() {
        "userMessage" => {
            for part in item["content"].as_array().into_iter().flatten() {
                if let Some(text) = part["text"].as_str() {
                    print!("You: {}{}", clean(text), clean("\n"));
                }
            }
        }
        "agentMessage" => print!(
            "DCL: {}{}",
            clean(item["text"].as_str().unwrap_or_default()),
            clean("\n")
        ),
        "commandExecution" | "fileChange" | "dynamicToolCall" | "mcpToolCall" => {
            let label = item["command"]
                .as_str()
                .or_else(|| item["tool"].as_str())
                .or_else(|| item["type"].as_str())
                .unwrap_or_default();
            eprint!(
                "[{}] {}{}",
                clean(item["status"].as_str().unwrap_or_default()),
                clean(label),
                clean("\n")
            );
        }
        _ => {}
    }
}

async fn session(socket: &mut WebSocket, input: &mut TerminalInput, thread: &str) -> Result<()> {
    let mut client = Client::default();
    let init = client.request("initialize", json!({
        "clientInfo": {"name": "dcl", "title": "DeepSeek Code", "version": env!("CARGO_PKG_VERSION")},
        "capabilities": {"experimentalApi": true}
    }));
    socket.send(Message::Text(init.to_string())).await?;
    let mut signals = crate::signals::interrupt_scope();
    let mut reading = None;
    loop {
        // Approval replays can arrive before thread/resume replies. Never
        // reinterpret a partially typed prompt as an approval (or vice versa).
        let approval = client.approvals.front();
        let busy = client.turn.is_some() || client.starting();
        let mode = (busy, approval.map(|r| r["id"].clone()));
        if reading.as_ref() != Some(&mode) {
            input.dismiss_answer().await?;
            reading = Some(mode);
        }
        let prompt = if let Some(request) = approval {
            let p = &request["params"];
            let action = p["command"]
                .as_str()
                .or_else(|| p["reason"].as_str())
                .unwrap_or("Tool request");
            format!("\n{}\nAllow? [y/N/session] ", clean(action))
        } else if busy {
            String::new()
        } else {
            "dcl> ".into()
        };
        let read = client.resumed
            && !client
                .pending
                .values()
                .any(|method| *method == "thread/read")
            && (!busy || approval.is_some() || io::stdin().is_terminal());
        let outgoing = tokio::select! {
            _ = signals.interrupted() => {
                if crate::signals::terminating() || !busy { return Ok(()) }
                signals.rearm();
                client.interrupt(thread).into_iter().collect()
            }
            incoming = socket.next() => match incoming.context("Remote disconnected")?? {
                Message::Text(text) => client.incoming(serde_json::from_str(&text)?, thread)?,
                Message::Close(_) => bail!("Remote disconnected"),
                _ => continue,
            },
            answer = input.read_answer(&prompt), if read => {
                match answer {
                    Ok(Some(line)) if matches!(line.trim(), "/exit" | "/quit") => return Ok(()),
                    Ok(Some(line)) => client.answer(line.trim(), thread).into_iter().collect(),
                    Ok(None) => return Ok(()),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted && busy => client.interrupt(thread).into_iter().collect(),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(()),
                    Err(error) => return Err(error.into()),
                }
            }
        };
        for message in outgoing {
            socket.send(Message::Text(message.to_string())).await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_replay_stream_and_another_turn() -> Result<()> {
        let mut client = Client::default();
        let init = client.request("initialize", json!({}));
        let requests = client.incoming(json!({"id": init["id"], "result": {}}), "saved")?;
        assert_eq!(requests[0]["method"], "initialized");
        assert_eq!(requests[1]["method"], "thread/resume");
        assert_eq!(requests[1]["params"], json!({"threadId":"saved"}));
        // The request id can coincide with an outgoing client request id.
        let id = &requests[1]["id"];
        client.incoming(json!({"id":id,"method":"item/commandExecution/requestApproval","params":{"threadId":"saved"}}), "saved")?;
        client.incoming(json!({"id":id,"result":{"thread":{"id":"saved","turns":[{"id":"a","status":"inProgress"}]}}}), "saved")?;
        assert_eq!(client.turn.as_deref(), Some("a"));
        assert_eq!(
            client.answer("yes", "saved"),
            Some(json!({"id":id,"result":{"decision":"accept"}}))
        );
        client.incoming(
            json!({"method":"item/agentMessage/delta","params":{"itemId":"i","delta":"hello"}}),
            "saved",
        )?;
        assert!(client.streamed.contains("i"));
        client.incoming(json!({"method":"item/completed","params":{"item":{"id":"i","type":"agentMessage","text":"hello"}}}), "saved")?;
        assert!(client.streamed.is_empty());
        client.incoming(
            json!({"method":"turn/completed","params":{"turn":{"id":"a"}}}),
            "saved",
        )?;
        let next = client.answer("next", "saved").unwrap();
        assert_eq!(next["method"], "turn/start");
        assert_eq!(next["params"]["input"][0]["text"], "next");
        assert!(client.interrupt("saved").is_none());
        let cancel = client.incoming(
            json!({"id":next["id"],"result":{"turn":{"id":"b"}}}),
            "saved",
        )?;
        assert_eq!(cancel[0]["method"], "turn/interrupt");
        assert_eq!(
            cancel[0]["params"],
            json!({"threadId":"saved", "turnId":"b"})
        );
        Ok(())
    }

    #[test]
    fn resolved_elsewhere_and_default_deny() -> Result<()> {
        let mut client = Client::default();
        for id in [1, 2] {
            client.incoming(json!({"id":id,"method":"item/fileChange/requestApproval","params":{"threadId":"saved"}}), "saved")?;
        }
        client.incoming(
            json!({"method":"serverRequest/resolved","params":{"requestId":1}}),
            "saved",
        )?;
        assert_eq!(
            client.answer("", "saved"),
            Some(json!({"id":2,"result":{"decision":"decline"}}))
        );
        assert!(client.approvals.is_empty());
        assert_eq!(clean("\x1b]0;injected\x07"), "]0;injected");
        Ok(())
    }
}
