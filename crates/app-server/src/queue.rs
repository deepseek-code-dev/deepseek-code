//! A submission stays editable until it is claimed for an ordinary turn.
//! Only app-server dispatches these inputs; the SDK worker never polls them.
use super::*;
use protocol::QueuedSubmission;

type QueueResult<T> = Result<T, (i64, String)>;

enum Claim<'a> {
    Idle,
    Completed,
    Start(Option<&'a str>),
}

/// Kept until the turn exits, even after its input has been committed. The
/// submission ID is stable; each attempt has a fresh fence for late workers.
pub(super) struct Delivery {
    pub id: String,
    pub receipt: Value,
    _lock: std::fs::File,
}

#[derive(Clone, Default)]
pub(super) struct Queue {
    items: Vec<QueuedSubmission>,
    paused: bool,
    revision: Option<i64>,
    instance: Option<String>,
    claim: Value,
}

impl Queue {
    fn load(
        engine: &impl Engine,
        id: &str,
        instance: Option<&str>,
        local: Option<&Self>,
    ) -> QueueResult<Self> {
        let Some((revision, mut data)) = engine.thread_queue(id, instance).map_err(internal)?
        else {
            return local
                .cloned()
                .ok_or_else(|| invalid("resume the thread first"));
        };
        Ok(Self {
            items: if data.is_null() {
                Vec::new()
            } else {
                serde_json::from_value(data["items"].take()).map_err(internal)?
            },
            paused: data["paused"].as_bool().unwrap_or(false),
            revision: Some(revision),
            instance: instance.map(str::to_owned),
            claim: data["claim"].clone(),
        })
    }

    fn commit(self, engine: &impl Engine, id: &str, local: Option<&mut Self>) -> QueueResult<()> {
        if let Some(revision) = self.revision {
            let instance = self
                .instance
                .as_deref()
                .ok_or_else(|| invalid("missing queue instance"))?;
            let mut data = json!({"items": self.items, "paused": self.paused});
            if !self.claim.is_null() {
                data["claim"] = self.claim;
            }
            engine
                .save_thread_queue(id, instance, revision, &data)
                .map_err(internal)?;
        } else if let Some(local) = local {
            *local = self;
        }
        Ok(())
    }

    fn index(&self, id: &str) -> QueueResult<usize> {
        self.items
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| invalid(format!("queued submission not found: {id}")))
    }

    fn list(&self, params: &Value) -> RpcResult {
        let (offset, limit) = page(params)?;
        let end = offset.saturating_add(limit).min(self.items.len());
        let cursor = (end < self.items.len()).then(|| end.to_string());
        Ok(json!({"data": self.items.get(offset..end).unwrap_or_default(), "nextCursor": cursor}))
    }

    fn edit(&mut self, method: &str, params: &Value, cwd: &Path, options: &Options) -> RpcResult {
        let id = || {
            params["queuedSubmissionId"]
                .as_str()
                .ok_or_else(|| invalid("queuedSubmissionId is required"))
        };
        match method {
            method::THREAD_QUEUE_DELETE => {
                let id = id()?;
                let before = self.items.len();
                self.items.retain(|item| item.id != id);
                Ok(json!({"deleted": self.items.len() != before}))
            }
            method::THREAD_QUEUE_REORDER => {
                let ids: Vec<String> =
                    serde_json::from_value(params["queuedSubmissionIds"].clone())
                        .map_err(|_| invalid("queuedSubmissionIds is required"))?;
                let mut positions = HashMap::new();
                for (index, id) in ids.iter().enumerate() {
                    positions.insert(id, index);
                }
                if ids.len() != self.items.len()
                    || positions.len() != ids.len()
                    || self
                        .items
                        .iter()
                        .any(|item| !positions.contains_key(&item.id))
                {
                    return Err(invalid(
                        "queue reorder must include every queued submission exactly once",
                    ));
                }
                self.items.sort_by_key(|item| positions[&item.id]);
                Ok(json!({}))
            }
            method::THREAD_QUEUE_ADD | method::THREAD_QUEUE_UPDATE => {
                let mut input = params["input"].clone();
                for part in input.as_array_mut().into_iter().flatten() {
                    if part["type"] == "localImage" {
                        if let Some(path) = part["path"].as_str() {
                            part["path"] = json!(cwd.join(path));
                        }
                    }
                }
                queue_content(options, &input)?;
                let metadata: Option<HashMap<String, String>> =
                    serde_json::from_value(params["responsesapiClientMetadata"].clone())
                        .map_err(|_| invalid("invalid responsesapiClientMetadata"))?;
                let item = if method == method::THREAD_QUEUE_ADD {
                    if self.items.len() + usize::from(!self.claim.is_null()) >= 100 {
                        return Err(invalid("queue cannot contain more than 100 submissions"));
                    }
                    let client = params["clientUserMessageId"]
                        .as_str()
                        .ok_or_else(|| invalid("clientUserMessageId is required"))?;
                    self.items.push(QueuedSubmission {
                        id: uuid::Uuid::new_v4().to_string(),
                        input: Vec::new(),
                        client_user_message_id: client.to_owned(),
                        responsesapi_client_metadata: metadata,
                    });
                    self.items.last_mut().unwrap()
                } else {
                    let index = self.index(id()?)?;
                    let item = &mut self.items[index];
                    if metadata.as_ref().is_some_and(|m| !m.is_empty()) {
                        item.responsesapi_client_metadata = metadata;
                    }
                    item
                };
                item.input = serde_json::from_value(input).map_err(internal)?;
                Ok(json!({"queuedSubmission": item}))
            }
            _ => Err((METHOD_NOT_FOUND, format!("method not found: {method}"))),
        }
    }
}

fn queue_content(options: &Options, input: &Value) -> RpcResult {
    let content = sdk_content(options, input)?;
    if !content.is_array() && content_text(&content).trim().is_empty() {
        return Err(invalid("input must not be empty"));
    }
    Ok(content)
}

impl<E: Engine> Server<E> {
    pub(super) async fn queue(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
    ) -> QueueResult<(Value, Option<NewTurn<E::Session>>)> {
        let id = thread_id(params)?;
        let server = self.clone();
        let method = method.to_owned();
        let params = params.clone();
        tokio::task::spawn_blocking(move || {
            let thread = server.loaded(&id);
            if method == method::THREAD_QUEUE_START {
                let thread = thread
                    .ok_or_else(|| invalid("resume the thread before starting a queued message"))?;
                let selected: Option<String> =
                    serde_json::from_value(params["queuedSubmissionId"].clone())
                        .map_err(|_| invalid("invalid queuedSubmissionId"))?;
                let turn = server
                    .claim(&thread, Claim::Start(selected.as_deref()))?
                    .ok_or_else(|| invalid("queue is empty"))?;
                let started = turn_json(
                    &turn.turn_id,
                    Vec::new(),
                    "notLoaded",
                    "inProgress",
                    None,
                    Some(turn.started_at),
                    None,
                );
                return Ok((json!({"turn":started}), Some(turn)));
            }
            // Editing a cold thread does not subscribe or start its worker.
            let cwd = if let Some(thread) = &thread {
                thread.cwd.clone()
            } else if let Some((cwd, _)) = server.engine.thread_metadata(&id).map_err(internal)? {
                cwd
            } else {
                server
                    .engine
                    .history(&id)
                    .map_err(internal)?
                    .and_then(|(row, _)| row.workspace_path)
                    .map(PathBuf::from)
                    .ok_or_else(|| invalid(format!("no rollout found for thread id {id}")))?
            };
            let instance = match &thread {
                Some(t) => t.instance.clone(),
                None => server.engine.thread_instance(&id).map_err(internal)?,
            };
            let mut state = thread.as_ref().map(|t| t.state.lock().unwrap());
            let mut queue = Queue::load(
                &*server.engine,
                &id,
                instance.as_deref(),
                state.as_ref().map(|s| &s.queue),
            )?;
            // Hide an in-flight submission from list/edit, but keep its slot in
            // the durable order. An orphan is editable again; revision CAS fences
            // a concurrent recovery or the original worker's late admission.
            let mut in_flight = None;
            if let Some(claimed) = queue.claim["id"].as_str() {
                let index = queue.index(claimed)?;
                let instance = instance
                    .as_deref()
                    .ok_or_else(|| invalid("missing queue instance"))?;
                if server.engine.lock_thread_queue(instance).is_ok() {
                    queue.claim = Value::Null;
                } else {
                    in_flight = Some((index, queue.items.remove(index)));
                }
            }
            if method == method::THREAD_QUEUE_LIST {
                return Ok((queue.list(&params)?, None));
            }
            let result = queue.edit(&method, &params, &cwd, &server.options)?;
            if result["deleted"] == false {
                return Ok((result, None));
            }
            if let Some((index, item)) = in_flight {
                queue.items.insert(index.min(queue.items.len()), item);
            }
            queue.commit(&*server.engine, &id, state.as_mut().map(|s| &mut s.queue))?;
            drop(state);
            server.notify(method::THREAD_QUEUE_CHANGED, json!({"threadId":id}));
            let turn = server
                .loaded(&id)
                .and_then(|t| server.resume_queued_turn(&t));
            Ok((result, turn))
        })
        .await
        .map_err(internal)?
    }

    pub(super) fn check_delivery(
        &self,
        thread: &Thread<E::Session>,
        delivery: &Delivery,
    ) -> Result<()> {
        let Some((_, data)) = self
            .engine
            .thread_queue(&thread.id, thread.instance.as_deref())?
        else {
            anyhow::bail!("Missing durable queue");
        };
        anyhow::ensure!(
            data["claim"] != delivery.receipt,
            "Worker finished without accepting the queued input"
        );
        Ok(())
    }

    pub(super) fn pause_queue(
        &self,
        thread: &Thread<E::Session>,
        state: &mut ThreadState,
        delivery: Option<&Delivery>,
    ) {
        if let Some(instance) = &thread.instance {
            match self
                .engine
                .pause_thread_queue(&thread.id, instance, delivery.map(|d| &d.receipt))
            {
                Ok(()) => return,
                Err(error) => eprintln!("Cannot persist queue pause: {error:#}"),
            }
        }
        state.queue.paused = true;
    }

    pub(super) fn resume_queued_turn(
        &self,
        thread: &Arc<Thread<E::Session>>,
    ) -> Option<NewTurn<E::Session>> {
        self.auto_claim(thread, Claim::Idle)
    }

    pub(super) fn next_queued_turn(
        &self,
        thread: &Arc<Thread<E::Session>>,
    ) -> Option<NewTurn<E::Session>> {
        self.auto_claim(thread, Claim::Completed)
    }

    fn auto_claim(
        &self,
        thread: &Arc<Thread<E::Session>>,
        mode: Claim<'_>,
    ) -> Option<NewTurn<E::Session>> {
        match self.claim(thread, mode) {
            Ok(turn) => turn,
            Err((_, message)) => {
                eprintln!("Cannot dispatch queue: {message}");
                None
            }
        }
    }

    fn claim(
        &self,
        thread: &Arc<Thread<E::Session>>,
        mode: Claim<'_>,
    ) -> QueueResult<Option<NewTurn<E::Session>>> {
        let mut state = thread.state.lock().unwrap();
        if state.active.is_some() {
            return match mode {
                Claim::Start(_) => Err(invalid("thread already has an active or pending turn")),
                _ => Ok(None),
            };
        }
        if !state.subscribed || self.disconnected.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut queue = Queue::load(
            &*self.engine,
            &thread.id,
            thread.instance.as_deref(),
            Some(&state.queue),
        )?;
        let index = match mode {
            Claim::Idle if queue.paused || state.queue.paused => return Ok(None),
            _ if !queue.claim.is_null() => {
                let claimed = queue.claim["id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid queue claim"))?;
                if matches!(mode, Claim::Start(Some(id)) if id != claimed) {
                    return Err(invalid("another submission is already claimed"));
                }
                queue.index(claimed)?
            }
            Claim::Start(Some(id)) => queue.index(id)?,
            Claim::Start(None) if queue.items.is_empty() => return Err(invalid("queue is empty")),
            _ => 0,
        };
        if queue.items.is_empty() {
            if queue.paused {
                queue.paused = false;
                queue.commit(&*self.engine, &thread.id, Some(&mut state.queue))?;
            }
            state.queue.paused = false;
            return Ok(None);
        }
        let (item, delivery) = if let Some(instance) = queue.instance.as_deref() {
            let guard = self.engine.lock_thread_queue(instance).map_err(internal)?;
            let item = queue.items[index].clone();
            queue.claim = json!({"id":item.id,"token":uuid::Uuid::new_v4().to_string()});
            let delivery = Delivery {
                id: item.id.clone(),
                receipt: queue.claim.clone(),
                _lock: guard,
            };
            (item, Some(delivery))
        } else {
            (queue.items.remove(index), None)
        };
        let input = Value::Array(item.input);
        let content = queue_content(&self.options, &input)?;
        // The thread lock keeps begin_turn infallible after the durable claim.
        queue.paused = false;
        queue.commit(&*self.engine, &thread.id, Some(&mut state.queue))?;
        state.queue.paused = false;
        let mut turn = self
            .begin_turn_locked(thread, &mut state, input, content, None, delivery)
            .expect("idle thread under lock");
        turn.client_user_message_id = Some(item.client_user_message_id);
        drop(state);
        self.notify(method::THREAD_QUEUE_CHANGED, json!({"threadId":thread.id}));
        Ok(Some(turn))
    }
}

#[cfg(test)]
mod tests;
