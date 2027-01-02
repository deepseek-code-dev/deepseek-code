use super::*;

#[test]
fn only_explicit_leading_mentions_can_request_capture() {
    let mut data = json!({"id":"71","type":0,"channel_id":"33","guild_id":"12",
        "author":{"id":"88"},"mentions":[{"id":"11"}]});
    for content in [
        "join",
        "jo<@11>in",
        "join <@11>",
        "<@&44> join",
        "<@11> <@11> leave",
    ] {
        data["content"] = json!(content);
        assert!(DiscordChannel::message("11", &data).is_none());
    }
    for content in ["<@!11> join", "<@11>join", " <@11>  Join "] {
        data["content"] = json!(content);
        assert!(
            matches!(DiscordChannel::message("11",&data), Some(InboundEvent::Message(m)) if m.mentioned_bot && m.text == "join"),
            "{content}"
        );
    }
    // Discord offers the role it made for the bot under the same name.
    let mut threads = incoming::Threads::default();
    threads.update(
        "GUILD_CREATE",
        &json!({"id":"12","roles":[{"id":"44","tags":{"bot_id":"11"}},{"id":"45","tags":{"bot_id":"99"}},{"id":"46"}]}),
    );
    data["mentions"] = json!([]);
    for (role, heard) in [("44", true), ("45", false), ("46", false)] {
        data["mention_roles"] = json!([role]);
        data["content"] = json!(format!("<@&{role}> leave"));
        let event = threads.message("11", &data);
        assert_eq!(matches!(&event, Some(InboundEvent::Message(m)) if m.mentioned_bot && m.text == "leave"), heard, "{role}");
        assert_eq!(event.is_some(), heard, "{role}");
    }
}

async fn command(ws: &mut Socket, room: Value) {
    loop {
        let cmd = read(ws).await;
        if cmd["op"] == 1 {
            push(ws, json!({"op":11})).await;
            continue;
        }
        assert_eq!(
            cmd,
            json!({"op":4,"d":{"guild_id":"12","channel_id":room,"self_mute":true,"self_deaf":false}})
        );
        break;
    }
}

#[tokio::test]
async fn pairs_both_orders_resumes_and_cancels_before_capture() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut ch = channel(&dir, &mock(identity()).await);
    ch.gateway = format!("ws://{}", listener.local_addr().unwrap());
    ch.login("fixture", None).await.unwrap();
    let access = ch.calls().unwrap();
    let (tx, mut rx) = mpsc::channel(32);
    let stop = CancellationToken::new();
    let scenario = async {
        let mut ws = handshake(&listener, 2).await;
        push(&mut ws, json!({"op":0,"s":2,"t":"GUILD_CREATE","d":{"id":"12",
            "threads":[{"id":"33","parent_id":"22"}],"voice_states":[{"user_id":"88","channel_id":"77"}]}})).await;
        let message = |s| {
            json!({"op":0,"s":s,"t":"MESSAGE_CREATE","d":{"id":"71","type":0,"channel_id":"33","guild_id":"12",
            "author":{"id":"88"},"content":"<@11> join","mentions":[{"id":"11"}]}})
        };
        push(&mut ws, message(3)).await;
        let InboundEvent::Message(m) = next(&mut rx).await else {
            panic!()
        };
        assert_eq!(m.target, target());
        assert!(access
            .find_current(&target(), "99")
            .await
            .unwrap()
            .is_none());
        let stale = access.find_current(&target(), "88").await.unwrap().unwrap();
        assert_eq!(stale.call_id, "77");
        push(&mut ws,json!({"op":0,"t":"VOICE_STATE_UPDATE","s":4,"d":{"guild_id":"12","channel_id":"78","user_id":"88"}})).await;
        push(&mut ws, json!({"op":7})).await;
        let mut ws = handshake(&listener, 6).await;
        push(&mut ws, message(6)).await;
        next(&mut rx).await;
        assert!(access.join(&stale, false, CancellationToken::new()).await.is_err());
        let call = access.find_current(&target(), "88").await.unwrap().unwrap();
        assert_eq!(call.call_id, "78");
        let mut seq = 6;
        for order in [true, false] {
            let response = async {
                command(&mut ws, json!("78")).await;
                let session = json!({"op":0,"t":"VOICE_STATE_UPDATE","d":{"guild_id":"12","channel_id":"78","user_id":"11","session_id":"session","self_mute":true,"self_deaf":false}});
                let server = json!({"op":0,"t":"VOICE_SERVER_UPDATE","d":{"guild_id":"12","endpoint":"mock.discord.media:443","token":"fixture"}});
                for mut frame in if order {
                    [session, server]
                } else {
                    [server, session]
                } {
                    seq += 1;
                    frame["s"] = json!(seq);
                    push(&mut ws, frame).await;
                }
            };
            let (conn, ()) = tokio::join!(access.join(&call, false, CancellationToken::new()), response);
            let mut conn = conn.unwrap();
            assert!(matches!(
                conn.events.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
            assert!(access.join(&call, false, CancellationToken::new()).await.is_err());
            // No public announcement: do not begin or connect to a media endpoint.
            conn.control.leave().await;
            conn.control.leave().await;
            command(&mut ws, Value::Null).await;
            assert!(conn.events.recv().await.is_none());
            seq += 1;
            push(&mut ws,json!({"op":0,"s":seq,"t":"VOICE_STATE_UPDATE","d":{"guild_id":"12","user_id":"11","channel_id":null}})).await;
            seq += 1;
            push(&mut ws, message(seq)).await;
            next(&mut rx).await;
        }
        let cancel = CancellationToken::new();
        let (result, ()) = tokio::join!(access.join(&call, false, cancel.clone()), async {
            command(&mut ws, json!("78")).await;
            cancel.cancel();
            command(&mut ws, Value::Null).await;
        });
        assert!(result.is_err());
        stop.cancel();
    };
    let (result, ()) = timeout(Duration::from_secs(12), async {
        tokio::join!(ch.start(tx, stop.clone()), scenario)
    })
    .await
    .unwrap();
    result.unwrap();
}
