use super::*;

struct Fake;

impl Engine for Fake {
    type Session = ();

    async fn turn(
        &self,
        _: &(),
        _: headless::TurnRequest,
        _: headless::Events,
        mut controls: headless::Controls,
    ) -> Result<Stop> {
        Ok(if matches!(controls.try_recv(), Ok(Control::Cancel)) {
            Stop::Cancelled
        } else {
            Stop::EndTurn
        })
    }
}

#[tokio::test]
async fn interrupt_pauses_until_selected_start_then_drains_once() {
    let (out, mut rx) = mpsc::unbounded_channel();
    let server = Arc::new(Server {
        runtime: SharedServer::new(Fake, Options::default()).runtime,
        connection: 0,
        out: Some(out),
    });
    let started = server.thread_start(&json!({})).await.unwrap();
    let id = &started["thread"]["id"];
    let add = |text: &str| {
        json!({"threadId":id, "clientUserMessageId":text,
        "input":[{"type":"text", "text":text}], "responsesapiClientMetadata":{"key":"value"}})
    };
    let (_, turn) = server
        .queue(method::THREAD_QUEUE_ADD, &add("first"))
        .await
        .unwrap();
    let (a, pending) = server
        .queue(method::THREAD_QUEUE_ADD, &add("a"))
        .await
        .unwrap();
    assert!(pending.is_none());
    let params = json!({"threadId":id});
    assert!(server
        .queue(method::THREAD_QUEUE_START, &params)
        .await
        .is_err());
    server.turn_interrupt(&params).unwrap();
    server.run_turn(turn.unwrap()).await;
    let (b, pending) = server
        .queue(method::THREAD_QUEUE_ADD, &add("b"))
        .await
        .unwrap();
    assert!(pending.is_none());
    let a = &a["queuedSubmission"]["id"];
    let b = &b["queuedSubmission"]["id"];
    let reorder = |ids: Value| json!({"threadId":id,"queuedSubmissionIds":ids});
    assert!(server
        .queue(method::THREAD_QUEUE_REORDER, &reorder(json!([a, a])))
        .await
        .is_err());
    server
        .queue(method::THREAD_QUEUE_REORDER, &reorder(json!([b, a])))
        .await
        .unwrap();
    let (page, _) = server
        .queue(method::THREAD_QUEUE_LIST, &json!({"threadId":id,"limit":1}))
        .await
        .unwrap();
    assert_eq!(page["nextCursor"], "1");
    assert_eq!(page["data"][0]["id"], *b);
    let edit = json!({"threadId":id,"queuedSubmissionId":a,"input":[{"type":"text","text":"edited"}],"responsesapiClientMetadata":{}});
    let (updated, _) = server
        .queue(method::THREAD_QUEUE_UPDATE, &edit)
        .await
        .unwrap();
    assert_eq!(
        updated["queuedSubmission"]["responsesapiClientMetadata"]["key"],
        "value"
    );
    let (c, _) = server
        .queue(method::THREAD_QUEUE_ADD, &add("c"))
        .await
        .unwrap();
    let delete = json!({"threadId":id,"queuedSubmissionId":c["queuedSubmission"]["id"]});
    for expected in [true, false] {
        assert_eq!(
            server
                .queue(method::THREAD_QUEUE_DELETE, &delete)
                .await
                .unwrap()
                .0["deleted"],
            expected
        );
    }
    let (result, next) = server
        .queue(method::THREAD_QUEUE_START, &edit)
        .await
        .unwrap();
    let next = next.unwrap();
    assert_eq!(result["turn"]["id"], next.turn_id);
    assert_eq!(next.content, "edited");
    server.run_turn(next).await;
    assert_eq!(
        server
            .queue(method::THREAD_QUEUE_LIST, &params)
            .await
            .unwrap()
            .0["data"],
        json!([])
    );
    let mut clients = Vec::new();
    let mut changes = 0;
    while let Ok(note) = rx.try_recv() {
        if note["method"] == method::THREAD_QUEUE_CHANGED {
            assert_eq!(note["params"], params);
            changes += 1;
        }
        let item = &note["params"]["item"];
        if note["method"] == method::ITEM_COMPLETED && item["type"] == "userMessage" {
            clients.push(item["clientId"].clone());
        }
    }
    assert_eq!(clients, [json!("first"), json!("a"), json!("b")]);
    // Four adds, three claims, reorder, update and one successful delete.
    assert_eq!(changes, 10);
}
