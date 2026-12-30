//! A single local Responses endpoint for both real dcl and the engine tests.
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::tungstenite::{
    handshake::server::{Request, Response},
    Message,
};

#[derive(Clone, Debug)]
pub struct Send {
    pub socket: Option<usize>,
    pub body: Value,
    pub bytes: usize,
}

#[derive(Default)]
pub struct Log {
    pub gets: Vec<axum::http::HeaderMap>,
    pub fallback_ids: Vec<Option<String>>,
    pub sends: Vec<Send>,
    pub pongs: usize,
    pub closed: usize,
}

pub struct Server {
    pub base: String,
    pub log: Arc<Mutex<Log>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn completed(id: &str, output: Value) -> Value {
    json!({"type":"response.completed","response":{"id":id,"model":"gpt-5.4","status":"completed",
        "usage":{"input_tokens":100,"output_tokens":7,"total_tokens":107,"input_tokens_details":{"cached_tokens":80}},"output":output}})
}

pub fn tool(index: usize) -> Vec<Value> {
    let id = format!("resp_{index}");
    let reasoning = json!({"type":"reasoning","id":format!("rs_{index}"),"summary":[],"encrypted_content":format!("opaque_{index}")});
    let call = json!({"type":"function_call","id":format!("fc_{index}"),"status":"completed",
        "call_id":format!("call_{index}"),"name":"Read","arguments":format!(r#"{{"file_path":"proof{index}.txt"}}"#)});
    vec![
        json!({"type":"response.created","response":{"id":id,"output":[]}}),
        json!({"type":"response.output_item.done","item":reasoning,"output_index":0}),
        json!({"type":"response.output_item.done","item":call,"output_index":1}),
        completed(&id, json!([reasoning, call])),
    ]
}

pub fn answer() -> Vec<Value> {
    vec![
        json!({"type":"response.output_text.delta","delta":"FINAL_ANSWER"}),
        completed(
            "resp_final",
            json!([{"type":"message","id":"msg_final","role":"assistant","status":"completed",
            "content":[{"type":"output_text","text":"FINAL_ANSWER","annotations":[]}]}]),
        ),
    ]
}

type Script = Arc<Mutex<VecDeque<Vec<Value>>>>;

impl Server {
    pub async fn start(reject: Option<u16>, steps: Vec<Vec<Value>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        // Ports can be recycled before the process-wide capability hint expires.
        // Each fixture is a new endpoint, even on a previously refused port.
        let path = format!("/{}/v1", uuid::Uuid::new_v4());
        let base = format!("http://{}{path}", listener.local_addr().unwrap());
        let route = format!("{path}/responses");
        let log = Arc::new(Mutex::new(Log::default()));
        let state = log.clone();
        let steps: Script = Arc::new(Mutex::new(steps.into()));
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let task = tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                let log = state.clone();
                let steps = steps.clone();
                let barrier = barrier.clone();
                let route = route.clone();
                tokio::spawn(async move {
                    let mut first = [0];
                    if tcp.peek(&mut first).await.unwrap_or(0) == 0 {
                        return;
                    }
                    if first[0] == b'P' {
                        http(tcp, log, steps, &route).await.unwrap();
                        return;
                    }
                    if first[0] == b'C' {
                        // As a forward proxy, it refuses tunnels.
                        read_head(&mut tcp).await.unwrap();
                        let refused = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n";
                        tcp.write_all(refused.as_bytes()).await.unwrap();
                        return;
                    }
                    if let Some(status) = reject {
                        log.lock().unwrap().gets.push(Default::default());
                        if status != 0 {
                            read_head(&mut tcp).await.unwrap();
                            let response = format!("HTTP/1.1 {status} Rejected\r\nRetry-After: 3\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                            tcp.write_all(response.as_bytes()).await.unwrap();
                        }
                        return;
                    }
                    let mut index = 0;
                    let mut socket = tokio_tungstenite::accept_hdr_async(
                        tcp,
                        |req: &Request, response: Response| {
                            assert_eq!(req.uri().path(), route);
                            let mut log = log.lock().unwrap();
                            log.gets.push(req.headers().clone());
                            index = log.gets.len();
                            Ok(response)
                        },
                    )
                    .await
                    .unwrap();
                    'requests: while let Some(Ok(Message::Text(text))) = socket.next().await {
                        log.lock().unwrap().sends.push(Send {
                            socket: Some(index),
                            body: serde_json::from_str(&text).unwrap(),
                            bytes: text.len(),
                        });
                        let step = steps
                            .lock()
                            .unwrap()
                            .pop_front()
                            .expect("unexpected WS request");
                        for event in step {
                            match event.as_str() {
                                Some("buffer_next_item") => {
                                    tokio::time::sleep(std::time::Duration::from_millis(1400)).await;
                                }
                                Some("barrier") => {
                                    barrier.wait().await;
                                }
                                Some("malformed") => {
                                    socket.send(Message::Text("not JSON".into())).await.unwrap();
                                }
                                Some("binary") => {
                                    socket.send(Message::Binary(vec![0])).await.unwrap();
                                }
                                Some("disconnect") => break 'requests,
                                Some("close") => {
                                    let _ = socket.close(None).await;
                                    break 'requests;
                                }
                                Some("ping") => {
                                    socket.send(Message::Ping(vec![42])).await.unwrap();
                                    assert_eq!(
                                        socket.next().await.unwrap().unwrap(),
                                        Message::Pong(vec![42])
                                    );
                                    log.lock().unwrap().pongs += 1;
                                }
                                _ => {
                                    if socket.send(Message::Text(event.to_string())).await.is_err()
                                    {
                                        break 'requests;
                                    }
                                }
                            }
                        }
                    }
                    log.lock().unwrap().closed += 1;
                });
            }
        });
        Self { base, log, task }
    }
}

/// A proxy that opens tunnels to any host name, all of which lead to `target`. It wants
/// `user:secret` on CONNECT. Returns its address and the requested destinations.
#[allow(dead_code)]
pub async fn tunnel_proxy(target: std::net::SocketAddr) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                let mut first = [0];
                tcp.peek(&mut first).await?;
                if first[0] == 5 {
                    let mut hello = [0; 2];
                    tcp.read_exact(&mut hello).await?;
                    tcp.read_exact(&mut vec![0; hello[1].into()]).await?;
                    tcp.write_all(&[5, 0]).await?;
                    let mut request = [0; 5];
                    tcp.read_exact(&mut request).await?;
                    assert_eq!(request[..4], [5, 1, 0, 3], "a host name, not an address");
                    let mut name = vec![0; request[4].into()];
                    tcp.read_exact(&mut name).await?;
                    let port = tcp.read_u16().await?;
                    let name = String::from_utf8(name).unwrap();
                    log.lock().unwrap().push(format!("socks5 {name}:{port}"));
                    tcp.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                } else {
                    let (head, _) = read_head(&mut tcp).await?;
                    let line = head.lines().next().unwrap();
                    log.lock().unwrap().push(line.to_owned());
                    let auth = "proxy-authorization: basic dxnlcjpzzwnyzxq=";
                    if !head.to_lowercase().contains(auth) {
                        let refused = "HTTP/1.1 407 No\r\nContent-Length: 0\r\n\r\n";
                        return tcp.write_all(refused.as_bytes()).await;
                    }
                    tcp.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await?;
                }
                let mut server = TcpStream::connect(target).await?;
                tokio::io::copy_bidirectional(&mut tcp, &mut server).await?;
                Ok::<_, std::io::Error>(())
            });
        }
    });
    (address, seen)
}

async fn read_head(tcp: &mut TcpStream) -> std::io::Result<(String, BufReader<&mut TcpStream>)> {
    let mut reader = BufReader::new(tcp);
    let mut head = String::new();
    loop {
        let n = reader.read_line(&mut head).await?;
        if n <= 2 {
            return Ok((head, reader));
        }
    }
}

async fn http(
    mut tcp: TcpStream,
    log: Arc<Mutex<Log>>,
    steps: Script,
    route: &str,
) -> std::io::Result<()> {
    let (head, mut reader) = read_head(&mut tcp).await?;
    let compact = head.starts_with(&format!("POST {route}/compact "));
    assert!(
        compact
            || head.starts_with(&format!("POST {route} "))
            || head.starts_with("POST http://127.0.0.1:1/v1/responses ")
    );
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .unwrap()
        .1
        .trim()
        .parse::<usize>()
        .unwrap();
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    log.lock().unwrap().fallback_ids.push(
        head.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case("x-llm-proxy-fallback-id"))
            .map(|(_, value)| value.trim().to_owned()),
    );
    log.lock().unwrap().sends.push(Send {
        socket: None,
        body,
        bytes: length,
    });
    let step = steps.lock().unwrap().pop_front().expect("unexpected POST");
    if compact {
        assert_eq!(step.len(), 1);
        assert_eq!(step[0]["object"], "response.compaction");
        let body = step[0].to_string();
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        return tcp.write_all(response.as_bytes()).await;
    }
    let disconnect = step.last().is_some_and(|event| event == "disconnect");
    let sse = step
        .iter()
        .take_while(|event| !event.is_string())
        .map(|e| format!("data: {e}\n\n"))
        .collect::<String>();
    if step
        .last()
        .is_some_and(|event| event == "chunked_disconnect")
    {
        // Drop after the last complete event, without the terminating zero chunk.
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{sse}\r\n", sse.len());
        return tcp.write_all(response.as_bytes()).await;
    }
    let length = sse.len() + usize::from(disconnect);
    let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{sse}");
    tokio::time::timeout(Duration::from_secs(10), tcp.write_all(response.as_bytes())).await?
}
