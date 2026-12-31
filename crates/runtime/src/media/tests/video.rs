use super::*;
use crate::native_engine::tool_loop::EngineEvent;
use std::time::Duration;
use tokio::{process::Command, sync::mpsc};

async fn clip(path: &Path) -> bool {
    if Command::new("ffmpeg")
        .arg("-version")
        .output()
        .await
        .is_err()
    {
        return false;
    }
    let result = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=gray:s=1280x720:r=20:d=4",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=4",
            "-vf",
            "drawbox=x=220:y=140:w=320:h=180:c=black:t=fill:enable='eq(n,23)'",
            "-threads",
            "1",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
        ])
        .arg(path)
        .output()
        .await
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    true
}

async fn read(path: &Path, args: Value, inputs: &[&str]) -> Vec<Value> {
    let result = read_path(path, &args).await.unwrap();
    let body = json!({"input":[{"type":"function_call_output","output":result["content"]}]});
    let wire = expand(body, &model(inputs), "openai-responses").await;
    wire["input"][0]["output"].as_array().unwrap().clone()
}

fn labels(parts: &[Value]) -> Vec<&str> {
    parts
        .iter()
        .enumerate()
        .filter(|(_, p)| p["type"] == "input_image")
        .map(|(i, _)| {
            let text = parts[i - 1]["text"].as_str().unwrap();
            assert!(text.starts_with("Frame at "));
            text
        })
        .collect()
}

#[tokio::test]
async fn frame_pages_follow_the_requested_rate_and_keep_modalities_separate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clip.mp4");
    if !clip(&path).await {
        return;
    }
    with_account_scope(
        AccountScope {
            data_dir: dir.path().join("account"),
            confined: false,
        },
        async {
            let inputs = &["image", "audio"];
            let parts = read(&path, json!({"fps":5,"output":"frames"}), inputs).await;
            let times = labels(&parts);
            assert_eq!(times.len(), 12);
            assert_eq!(times[11], "Frame at 2.300s:");
            assert!(parts.iter().any(|p| p["text"]
                .as_str()
                .is_some_and(|s| s.contains("start_seconds=2.400000"))));
            assert!(!parts.iter().any(|p| p["type"] == "input_audio"));
            let parts = read(
                &path,
                json!({"start_seconds":2.4,"fps":5,"resolution":"original"}),
                inputs,
            )
            .await;
            assert_eq!(labels(&parts)[0], "Frame at 2.500s:");
            assert_eq!(labels(&parts).len(), 8);
            let jpeg = parts.iter().find_map(|p| p["image_url"].as_str()).unwrap();
            let bytes = STANDARD.decode(jpeg.split_once(',').unwrap().1).unwrap();
            assert_eq!(image::load_from_memory(&bytes).unwrap().width(), 1280);
            assert_eq!(parts.last().unwrap()["type"], "input_audio");
            let single = read(
                &path,
                json!({"start_seconds":1.15,"end_seconds":1.20,"output":"frames"}),
                inputs,
            )
            .await;
            assert_eq!(labels(&single), ["Frame at 1.150s:"]);
            assert!(single.last().unwrap()["text"]
                .as_str()
                .unwrap()
                .contains("resolution=\"original\""));
            let brief = read(
                &path,
                json!({"start_seconds":1.5,"end_seconds":1.7,"output":"frames"}),
                inputs,
            )
            .await;
            assert_eq!(
                labels(&brief),
                [
                    "Frame at 1.500s:",
                    "Frame at 1.550s:",
                    "Frame at 1.600s:",
                    "Frame at 1.650s:",
                ]
            );
            let args = json!({"start_seconds":1,"end_seconds":2,"output":"audio"});
            let parts = read(&path, args.clone(), inputs).await;
            assert!(labels(&parts).is_empty() && parts.last().unwrap()["type"] == "input_audio");
            let parts = read(&path, args, &["text"]).await;
            assert!(parts.last().unwrap()["text"]
                .as_str()
                .unwrap()
                .contains("dcl voice-config"));
            assert!(read_path(&path, &json!({"output":"audio","scan":true}))
                .await
                .is_err());
            assert!(read_path(&path, &json!({"resolution":"giant"}))
                .await
                .is_err());
        },
    )
    .await;
}

#[tokio::test]
async fn scan_sees_a_single_frame_reports_progress_replays_and_invalidates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clip.mp4");
    if !clip(&path).await {
        return;
    }
    let (tx, mut rx) = mpsc::channel(64);
    let account = AccountScope {
        data_dir: dir.path().join("account"),
        confined: false,
    };
    with_account_scope(account, async {
        let args = json!({"scan":true,"start_seconds":0.5,"end_seconds":3});
        let first = scope(
            tx.clone(),
            None,
            read(&path, args.clone(), &["image", "audio"]),
        )
        .await;
        assert_eq!(
            labels(&first),
            ["Frame at 1.100s:", "Frame at 1.150s:", "Frame at 1.200s:"]
        );
        let summary = first[2]["text"].as_str().unwrap();
        assert!(
            summary.contains("50 frames checked")
                && summary.contains("1.150s for 0.050s")
                && summary.contains("black"),
            "{summary}"
        );
        assert!(!first.iter().any(|p| p["type"] == "input_audio"));
        let saved = scope(tx.clone(), None, read_path(&path, &args))
            .await
            .unwrap();
        let mut statuses = Vec::new();
        while let Ok(EngineEvent::MediaNotice(line)) = rx.try_recv() {
            statuses.push(line);
        }
        assert!(statuses.iter().any(|s| s.contains('%')));
        assert!(statuses.last().unwrap().contains("cached"));
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        let text = scope(tx, None, read(&path, args, &["text"])).await;
        assert!(labels(&text).is_empty() && text[2]["text"] == summary);
        assert!(matches!(rx.recv().await,
            Some(EngineEvent::MediaNotice(s)) if s.contains("Scanning video locally")
        ));
        fs::remove_file(&path).unwrap();
        let replay = expand(
            json!({"input":[{"role":"user","content":saved["content"]}]}),
            &model(&["image"]),
            "openai-responses",
        )
        .await;
        assert_eq!(replay["input"][0]["content"], Value::Array(first));
        let response = json!({"functionResponse":{"response":{"result":saved["content"]}}});
        let gemini = expand(
            json!({"contents":[{"role":"user","parts":[response]}]}),
            &model(&["image", "video"]),
            "google-generative-ai",
        )
        .await;
        let parts = gemini["contents"][0]["parts"].as_array().unwrap();
        let labelled = parts.windows(2).filter(|p| {
            p[0]["text"]
                .as_str()
                .is_some_and(|s| s.starts_with("Frame at "))
                && p[1]["inlineData"]["mimeType"] == "image/jpeg"
        });
        assert_eq!(labelled.count(), 3);
        assert!(!gemini.to_string().contains("\"mimeType\":\"video/mp4\""));
    })
    .await;
}

#[tokio::test]
async fn dropping_an_active_scan_does_not_publish_a_partial_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clip.mp4");
    if !clip(&path).await {
        return;
    }
    let (tx, mut rx) = mpsc::channel(32);
    let args = json!({"scan":true});
    let account = AccountScope {
        data_dir: dir.path().join("account"),
        confined: false,
    };
    with_account_scope(account, async {
        let scan = scope(tx, None, read_path(&path, &args));
        tokio::select! {
            biased;
            status = rx.recv() => assert!(matches!(status,
                Some(EngineEvent::MediaNotice(s)) if s.contains("Scanning video")
            )),
            _ = scan => panic!("scan completed before progress"),
        }
        assert_eq!(fs::read_dir(root().unwrap()).unwrap().count(), 0);
    })
    .await;
}

#[tokio::test]
async fn sampled_large_audio_still_uses_native_audio_when_available() {
    let dir = tempfile::tempdir().unwrap();
    let mut snapshot = Snapshot::new("large.wav", "audio/wav", 20_000_000, None);
    snapshot.samples = Some(source::Samples {
        info: sample::Info {
            audio: true,
            duration: 600.,
            ..Default::default()
        },
        frames: vec![],
        audio: Some(blob(dir.path(), b"RIFFsample").unwrap()),
        scan: None,
        budget_stop: None,
        frame_error: None,
    });
    let block = snapshot.save(dir.path()).unwrap();
    let id = Uuid::parse_str(block["source"]["id"].as_str().unwrap()).unwrap();
    let (_, parts, _) =
        delivery::resolve(dir.path(), id, &model(&["audio"]), Route::Responses, 4096)
            .await
            .unwrap();
    assert!(matches!(parts.last(), Some(Part::Data { mime, .. }) if mime == "audio/wav"));
}

#[tokio::test]
async fn tight_wire_budget_never_orphans_a_frame_label() {
    let dir = tempfile::tempdir().unwrap();
    let mut snapshot = Snapshot::new(
        "video.mp4",
        "video/mp4",
        100,
        Some(&json!({"fps":2,"resolution":"original"})),
    );
    let hash = blob(dir.path(), &vec![0; 800_000]).unwrap();
    snapshot.samples = Some(source::Samples {
        info: sample::Info {
            video: true,
            duration: 1.,
            fps: 20.,
            audio: false,
        },
        frames: vec![(0.25, hash.clone()), (0.75, hash)],
        audio: None,
        scan: None,
        budget_stop: None,
        frame_error: None,
    });
    let block = snapshot.save(dir.path()).unwrap();
    let id = Uuid::parse_str(block["source"]["id"].as_str().unwrap()).unwrap();
    let (_, parts, _) = delivery::resolve(
        dir.path(),
        id,
        &model(&["image"]),
        Route::Responses,
        1_200_000,
    )
    .await
    .unwrap();
    assert!(parts.iter().map(Part::cost).sum::<usize>() < 1_200_000);
    let wire: Vec<_> = parts
        .into_iter()
        .map(|p| Route::Responses.encode(p))
        .collect();
    assert_eq!(labels(&wire), ["Frame at 0.250s:"]);
    let text = serde_json::to_string(&wire).unwrap();
    assert_eq!(text.matches("Frame at").count(), 1);
    assert!(
        text.contains("budget reached after 1 frame") && text.contains("start_seconds=0.500000")
    );
}

#[tokio::test]
async fn transcript_uses_absolute_times_and_caches_only_for_this_range_and_service() {
    use axum::{routing::post, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Fixture;
    impl crate::services::Credentials for Fixture {
        fn get(&self, _: &str) -> Result<String> {
            Ok("fixture".into())
        }
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let calls = hits.clone();
    let app = Router::new().route(
        "/stt",
        post(move |body: axum::body::Bytes| async move {
            let raw = String::from_utf8_lossy(&body);
            assert!(raw.contains("verbose_json") && raw.contains("RIFFsample"));
            calls.fetch_add(1, Ordering::SeqCst);
            Json(json!({"text":"words","segments":[{"start":0.25,"end":0.75,"text":"words"}]}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = crate::services::voice::VoiceConfig {
        endpoint: format!("http://{}/stt", listener.local_addr().unwrap()),
        model: "test".into(),
        credential: "fixture".into(),
        language: None,
    };
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let digest = blob(dir.path(), b"RIFFsample").unwrap();
    let paths = crate::runtime::RuntimePaths::new(dir.path().to_owned()).unwrap();
    for (time, expected) in [(5., 1), (5., 1), (10., 2), (10., 3)] {
        if expected == 3 {
            config.model = "other".into();
        }
        let text = transcript::cached(dir.path(), &digest, time, time + 1., &config, &Fixture, &paths)
            .await
            .unwrap();
        assert!(text.contains(&format!("[{time}.250–{time}.750s] words")));
        assert_eq!(hits.load(Ordering::SeqCst), expected);
    }
    server.abort();
}
