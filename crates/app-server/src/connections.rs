//! A connection owns RPC replies, not running turns. Only subscribers receive
//! a thread's events, including approval requests still live at resume time.
use super::*;
use tokio::io::AsyncWriteExt;

/// Clone one handle per transport. Closing a peer does not stop the engine.
pub struct SharedServer<E: Engine> {
    pub(super) runtime: Arc<Runtime<E>>,
}

impl<E: Engine> Clone for SharedServer<E> {
    fn clone(&self) -> Self {
        Self {
            runtime: self.runtime.clone(),
        }
    }
}

impl<E: Engine> SharedServer<E> {
    pub fn new(engine: E, options: Options) -> Self {
        Self {
            runtime: Arc::new(Runtime {
                engine: Arc::new(engine),
                options,
                threads: Mutex::default(),
                routes: Mutex::default(),
                next_id: AtomicI64::new(1),
                disconnected: AtomicBool::new(false),
            }),
        }
    }

    /// Serve one newline-delimited JSON stream. A slow peer must reconnect
    /// rather than blocking other clients or buffering unbounded tool output.
    pub async fn serve(&self, input: impl AsyncRead, output: impl AsyncWrite) -> Result<()> {
        let connection = self.runtime.next_id.fetch_add(1, Ordering::Relaxed);
        let server = Arc::new(Server {
            runtime: self.runtime.clone(),
            connection,
            out: None,
        });
        let (tx, mut rx) = mpsc::channel(1024);
        let (disconnect, dropped) = oneshot::channel();
        self.runtime.routes.lock().unwrap().clients.insert(
            connection,
            Client {
                tx,
                disconnect: Some(disconnect),
                threads: HashSet::new(),
            },
        );
        // Transport cancellation can drop this future without reading EOF.
        let _guard = Connected(&self.runtime.routes, connection);
        let write = async {
            tokio::pin!(output);
            while let Some(value) = rx.recv().await {
                let mut bytes = serde_json::to_vec(&value)?;
                bytes.push(b'\n');
                output.write_all(&bytes).await?;
                output.flush().await?;
            }
            Ok(())
        };
        tokio::select! {
            result = read(server, input) => result,
            result = write => result,
            _ = dropped => anyhow::bail!("app-server client fell behind"),
        }
    }
}

struct Connected<'a>(&'a Mutex<Routes>, i64);

impl Drop for Connected<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().clients.remove(&self.1);
    }
}

struct Client {
    tx: mpsc::Sender<Value>,
    disconnect: Option<oneshot::Sender<()>>,
    threads: HashSet<String>,
}

impl Client {
    fn send(&mut self, message: Value) {
        if self.tx.try_send(message).is_err() {
            if let Some(stop) = self.disconnect.take() {
                let _ = stop.send(());
            }
        }
    }
}

pub(super) struct Approval {
    thread: String,
    request: Value,
    reply: oneshot::Sender<Value>,
}

#[derive(Default)]
pub(super) struct Routes {
    clients: HashMap<i64, Client>,
    pub(super) pending: HashMap<i64, Approval>,
}

impl Routes {
    pub(super) fn answer(&mut self, connection: i64, id: i64, message: Value) {
        let Some(approval) = self.pending.get(&id) else {
            return;
        };
        if connection != 0
            && !self
                .clients
                .get(&connection)
                .is_some_and(|c| c.threads.contains(&approval.thread))
        {
            return;
        }
        // The first answer is final across all clients, even with concurrent replies.
        if let Some(approval) = self.pending.remove(&id) {
            let _ = approval.reply.send(message);
        }
    }

    pub(super) fn unsubscribe(&mut self, connection: i64, id: &str) -> (&'static str, bool) {
        if self
            .clients
            .get_mut(&connection)
            .is_some_and(|client| client.threads.remove(id))
        {
            ("unsubscribed", true)
        } else {
            ("notSubscribed", false)
        }
    }

    fn broadcast(&mut self, thread: &str, message: &Value) {
        for client in self
            .clients
            .values_mut()
            .filter(|c| c.threads.contains(thread))
        {
            client.send(message.clone());
        }
    }
}

impl<E: Engine> Server<E> {
    pub(super) fn subscribe(&self, id: &str) {
        let mut routes = self.routes.lock().unwrap();
        let Routes { clients, pending } = &mut *routes;
        let Some(client) = clients.get_mut(&self.connection) else {
            return;
        };
        if client.threads.insert(id.to_owned()) {
            for approval in pending.values().filter(|p| p.thread == id) {
                client.send(approval.request.clone());
            }
        }
    }

    pub(super) fn reply(&self, message: Value) {
        if let Some(out) = &self.out {
            let _ = out.send(message);
        } else if let Some(client) = self
            .routes
            .lock()
            .unwrap()
            .clients
            .get_mut(&self.connection)
        {
            client.send(message);
        }
    }

    pub(super) fn send(&self, message: Value) {
        if self.out.is_none() && message.get("method").is_some() {
            let params = &message["params"];
            if let Some(id) = params["threadId"]
                .as_str()
                .or_else(|| params["thread"]["id"].as_str())
            {
                self.routes.lock().unwrap().broadcast(id, &message);
                return;
            }
        }
        self.reply(message);
    }

    pub(super) fn request_approval(
        &self,
        thread: &str,
        id: i64,
        request: Value,
        reply: oneshot::Sender<Value>,
    ) {
        let mut routes = self.routes.lock().unwrap();
        if self.disconnected.load(Ordering::Acquire) {
            return;
        }
        if let Some(out) = &self.out {
            let _ = out.send(request.clone());
        } else {
            routes.broadcast(thread, &request);
        }
        routes.pending.insert(
            id,
            Approval {
                thread: thread.to_owned(),
                request,
                reply,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, split, DuplexStream};

    struct Approve;
    impl Engine for Approve {
        type Session = ();

        fn auto_classifier_configured(&self) -> Option<bool> {
            Some(false)
        }

        async fn turn(
            &self,
            _: &(),
            request: headless::TurnRequest,
            events: headless::Events,
            mut controls: headless::Controls,
        ) -> Result<Stop> {
            assert!(request.durable_approvals);
            let (reply, verdict) = oneshot::channel();
            events
                .send(TurnEvent::Permission {
                    id: "call".into(),
                    name: "Bash".into(),
                    input: json!({"command":"pwd"}),
                    reply,
                })
                .unwrap();
            if request.permission_mode.as_deref() == Some("ask") {
                let Some(Control::SetPermissionMode { mode, reply }) = controls.recv().await else {
                    panic!("missing mode change");
                };
                assert_eq!(mode, "bypass");
                reply.send(Err(anyhow::anyhow!("worker refused"))).unwrap();
            }
            assert_eq!(verdict.await?, Verdict::Once);
            events.send(TurnEvent::Text("approved".into())).unwrap();
            Ok(Stop::EndTurn)
        }
    }

    struct Peer(BufReader<DuplexStream>);
    impl Peer {
        fn connect(server: SharedServer<Approve>) -> Self {
            let (client, stream) = duplex(16384);
            let (input, output) = split(stream);
            tokio::spawn(async move { server.serve(input, output).await.unwrap() });
            Self(BufReader::new(client))
        }

        async fn send(&mut self, value: Value) {
            self.0
                .get_mut()
                .write_all(format!("{value}\n").as_bytes())
                .await
                .unwrap();
        }

        async fn next(&mut self) -> Value {
            let mut line = String::new();
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                self.0.read_line(&mut line),
            )
            .await
            .unwrap()
            .unwrap();
            serde_json::from_str(&line).unwrap()
        }

        async fn until(&mut self, method: &str) -> Value {
            loop {
                let value = self.next().await;
                assert!(value["error"].is_null(), "{value}");
                if value["method"] == method {
                    return value;
                }
            }
        }
    }

    #[tokio::test]
    async fn rejected_live_mode_change_keeps_the_original_approval_and_mode() {
        let server = SharedServer::new(Approve, Options::default());
        let mut peer = Peer::connect(server.clone());
        peer.send(json!({"id":1,"method":"thread/start","params":{"permissionMode":"ask"}}))
            .await;
        let id = peer.until("thread/started").await["params"]["thread"]["id"].clone();
        assert_eq!(peer.next().await["result"]["permissionMode"], "ask");
        peer.send(json!({"id":2,"method":"turn/start","params":{"threadId":id,"input":[{"type":"text","text":"pwd"}]}})).await;
        let method = "item/commandExecution/requestApproval";
        let approval = peer.until(method).await;
        peer.send(json!({"id":3,"method":"thread/settings/update","params":{"threadId":id,"permissionMode":"bypass"}})).await;
        assert_eq!(peer.next().await["error"]["message"], "worker refused");
        drop(peer);
        let mut peer = Peer::connect(server);
        peer.send(json!({"id":4,"method":"thread/resume","params":{"threadId":id}}))
            .await;
        assert_eq!(peer.until(method).await, approval);
        let result = peer.next().await;
        assert_eq!(result["result"]["permissionMode"], "ask");
        assert_eq!(
            result["result"]["thread"]["status"]["activeFlags"],
            json!(["waitingOnApproval"])
        );
        peer.send(json!({"id":approval["id"],"result":{"decision":"accept"}}))
            .await;
        assert_eq!(
            peer.until("serverRequest/resolved").await["params"]["requestId"],
            approval["id"]
        );
        peer.until("turn/completed").await;
    }

    #[tokio::test]
    async fn subscriptions_isolate_replies_and_replay_pending_approval_after_disconnect() {
        let server = SharedServer::new(Approve, Options::default());
        let mut a = Peer::connect(server.clone());
        let mut b = Peer::connect(server.clone());
        a.send(json!({"id":1,"method":"thread/start","params":{}}))
            .await;
        let id = a.until("thread/started").await["params"]["thread"]["id"].clone();
        let started = a.next().await;
        assert_eq!(started["result"]["thread"]["id"], id);
        assert_eq!(started["result"]["autoClassifierConfigured"], false);
        b.send(json!({"id":1,"method":"thread/loaded/list","params":{}}))
            .await;
        assert_eq!(b.next().await["result"]["data"], json!([id]));
        let resume = json!({"id":2,"method":"thread/resume","params":{"threadId":id}});
        b.send(resume.clone()).await;
        assert_eq!(b.next().await["result"]["thread"]["id"], id);
        a.send(json!({"id":2,"method":"turn/start","params":{"threadId":id,"input":[{"type":"text","text":"pwd"}]}})).await;
        let method = "item/commandExecution/requestApproval";
        let approval = a.until(method).await;
        assert_eq!(b.until(method).await, approval);
        drop(a);
        let mut c = Peer::connect(server);
        let deny = json!({"id":approval["id"],"result":{"decision":"decline"}});
        c.send(deny.clone()).await; // A non-subscriber cannot resolve it.
        c.send(resume).await;
        assert_eq!(c.until(method).await, approval);
        b.send(json!({"id":approval["id"],"result":{"decision":"accept"}}))
            .await;
        c.until("serverRequest/resolved").await;
        c.send(deny).await;
        assert_eq!(
            b.until("item/agentMessage/delta").await["params"]["delta"],
            "approved"
        );
        assert_eq!(
            c.until("turn/completed").await["params"]["turn"]["status"],
            "completed"
        );
    }
}
