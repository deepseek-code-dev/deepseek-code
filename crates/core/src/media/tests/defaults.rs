use super::*;
use crate::native_engine::tool_loop::EngineEvent;
use delivery::{decide, Delivery::*, Inputs};
use tokio::{process::Command, sync::mpsc};

#[test]
fn route_by_input_matrix() {
    // Native video capability must never authorize uploading a video.
    let routes = [
        (Route::Codex, true, false, true),
        (Route::Responses, true, true, true),
        (Route::Chat, true, true, true),
        (Route::Anthropic, true, true, false),
        (Route::Gemini, true, true, true),
        (Route::Other, false, false, false),
    ];
    let states = [None, Some(false), Some(true)];
    for (route, images, documents, sound) in routes {
        for n in 0..27 {
            let input = Inputs {
                image: states[n % 3],
                pdf: states[n / 3 % 3],
                audio: states[n / 9 % 3],
                pdf_text_only: false,
            };
            let frames = images && input.image != Some(false);
            let audio = sound && input.audio == Some(true);
            let pdf = match (documents && input.pdf == Some(true), frames) {
                (true, _) => Original,
                (false, true) => Pages,
                _ => Text,
            };
            let video = || {
                if frames || audio {
                    Sample { frames, audio }
                } else {
                    Note
                }
            };
            for (mime, segment, expected) in [
                ("application/pdf", false, pdf),
                ("audio/mpeg", false, if audio { Original } else { Note }),
                ("audio/wav", true, if audio { Audio } else { Note }),
                ("audio/flac", false, if audio { Audio } else { Note }),
                ("video/mp4", false, video()),
                ("video/mp4", true, video()),
            ] {
                assert_eq!(
                    decide(input, route, mime, segment),
                    expected,
                    "{route:?} {input:?} {mime} segment={segment}"
                );
            }
            assert_eq!(
                decide(
                    Inputs {
                        pdf_text_only: true,
                        ..input
                    },
                    route,
                    "application/pdf",
                    false
                ),
                Text
            );
        }
    }
}

fn unknown() -> ModelConfig {
    let mut config = model(&[]);
    config.input = None;
    config.catalog_input = None;
    config.id = "unlisted-fixture-m2".into();
    config
}

fn account(dir: &Path) -> AccountScope {
    AccountScope {
        data_dir: dir.join("account"),
        confined: false,
    }
}

fn request(block: &Value) -> Value {
    json!({"input":[{"type":"compaction","encrypted_content":"opaque"}, {"role":"user","content":marker(block).unwrap()}]})
}

#[tokio::test]
async fn custom_provider_finds_cached_models_dev_by_bare_id() {
    let dir = tempfile::tempdir().unwrap();
    with_account_scope(account(dir.path()), async {
        let paths = crate::runtime::RuntimePaths::new(crate::runtime::resolve_default_data_dir().unwrap()).unwrap();
        let cache = paths.layout().cache_dir("models-dev");
        fs::create_dir_all(&cache).unwrap();
        let catalog = json!({"fetched_at":1,"providers":[{
            "id":"vendor","name":"Vendor","base_url":"https://example.invalid","protocol":"openai-responses",
            "models":[{"id":"vendor/m2-catalog-test","name":"Test","input":["text","image","audio"],"reasoning":false,"tool_call":true}]
        }]});
        fs::write(cache.join("catalog-v1.json"),catalog.to_string()).unwrap();
        let mut config = unknown();
        config.id = "gateway/other/M2-CATALOG-TEST[1M]".into();
        assert_eq!(config.inputs().unwrap(), ["text", "image", "audio"]);
        config.input = Some(vec!["text".into()]);
        assert_eq!(config.accepts("audio"), Some(false));
    }).await;
}

#[tokio::test]
async fn undeclared_audio_warns_user_once_and_never_sends_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    with_account_scope(
        account(dir.path()),
        scope(tx, None, async {
            let block = store(&root().unwrap(), "voice.mp3", b"ID3fixture", None).unwrap();
            for _ in 0..2 {
                let result = expand(request(&block), &unknown(), "openai-codex-responses")
                    .await
                    .to_string();
                assert!(!result.contains("input_audio") && result.contains("enable Audio"));
            }
        }),
    )
    .await;
    let EngineEvent::MediaNotice(line) = rx.recv().await.unwrap() else {
        panic!()
    };
    assert!(
        line.contains("voice.mp3") && line.contains("enable Audio") && line.contains("/provider")
    );
    assert_eq!(line.lines().count(), 1);
    assert!(rx.recv().await.is_none());
}

#[tokio::test]
async fn pdf_unknown_uses_png_and_oversized_original_uses_derived_pages() {
    let dir = tempfile::tempdir().unwrap();
    with_account_scope(account(dir.path()), async {
        let fixture = include_bytes!("../../../tests/fixtures/queue-text.pdf");
        let mut doc = lopdf::Document::load_mem(fixture).unwrap();
        doc.add_object(lopdf::Stream::new(
            lopdf::Dictionary::new(),
            vec![0; 23 * 1024 * 1024],
        ));
        let path = dir.path().join("large.pdf");
        doc.save(&path).unwrap();
        drop(doc);
        assert!(path.metadata().unwrap().len() > MAX_BYTES as u64);
        let block = from_path(&path).await.unwrap();
        fs::remove_file(path).unwrap();
        let rendered = Command::new("pdftoppm").arg("-v").output().await.is_ok();
        for (config, protocol) in [
            (unknown(), "openai-codex-responses"),
            (model(&["text", "image", "pdf"]), "openai-responses"),
        ] {
            let body = expand(request(&block), &config, protocol).await.to_string();
            assert!(body.contains("PDF_QUEUE_CODE_7391") && !body.contains("input_file"));
            if protocol == "openai-responses" {
                assert!(body.contains("request budget"));
            }
            if rendered && cfg!(unix) {
                assert!(body.contains("input_image"));
            }
        }
    })
    .await;
}

async fn generate(path: &Path, args: &[&str]) {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin"])
        .args(args)
        .args(["-threads", "1"])
        .arg(path)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn large_path_samples_survive_resume_and_reject_changed_or_deleted_segments() {
    if Command::new("ffmpeg")
        .arg("-version")
        .output()
        .await
        .is_err()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clip.mp4");
    generate(
        &path,
        &[
            "-f",
            "lavfi",
            "-i",
            "color=blue:s=96x72:r=10:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=2",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
        ],
    )
    .await;
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(24 * 1024 * 1024).unwrap();
    let block = with_account_scope(account(dir.path()), from_path(&path))
        .await
        .unwrap();
    assert_eq!(block["source"]["type"], "media_ref");
    let cwd = dir.path().to_str().unwrap();
    let args = json!({"file_path":"clip.mp4","start_seconds":0.5,"end_seconds":1.5,"fps":2});
    let (tx, _rx) = mpsc::channel(16);
    let config = model(&["text", "image", "audio"]);
    let saved = with_account_scope(
        account(dir.path()),
        scope(tx.clone(), None, async {
            let original = expand(request(&block), &unknown(), "openai-codex-responses")
                .await
                .to_string();
            assert_eq!(original.matches("input_image").count(), 8);
            assert!(!original.contains("input_audio"));
            assert!(original.contains("duration 2.00s") && original.contains("0.00–2.00s"));
            let range =
                crate::tools::read::execute_bound_async(args.clone(), cwd, None, tx.clone())
                    .await
                    .unwrap();
            file.set_modified(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(60),
            )
            .unwrap();
            let error =
                crate::tools::read::execute_bound_async(args.clone(), cwd, None, tx.clone())
                    .await
                    .unwrap_err();
            assert!(error.to_string().contains("gone or changed"));
            let mut body = request(&block);
            body["input"]
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"function_call_output","output":range["content"]}));
            assert!(!body.to_string().contains("base64"));
            assert!(fs::read_dir(root().unwrap()).unwrap().flatten().all(|f| f
                .metadata()
                .unwrap()
                .len()
                < 1024 * 1024));
            body.to_string()
        }),
    )
    .await;
    drop(file);
    fs::remove_file(&path).unwrap();
    with_account_scope(
        account(dir.path()),
        scope(tx.clone(), None, async {
            let body: Value = serde_json::from_str(&saved).unwrap();
            let restored = expand(body.clone(), &config, "openai-codex-responses")
                .await
                .to_string();
            assert_eq!(restored.matches("input_image").count(), 10);
            assert_eq!(restored.matches("input_audio").count(), 2);
            assert!(
                restored.contains("0.50–1.50s")
                    && restored.contains("omit start_seconds, end_seconds and fps")
            );
            assert!(
                restored.contains("0.800s")
                    && restored.contains("1.300s")
                    && restored.contains("opaque")
            );
            let error = crate::tools::read::execute_bound_async(args, cwd, None, tx)
                .await
                .unwrap_err();
            assert!(error.to_string().contains("gone or changed"));
            let text = expand(body, &model(&["text"]), "openai-codex-responses")
                .await
                .to_string();
            assert!(text.contains("duration 2.00s") && !text.contains("base64"));
        }),
    )
    .await;
}

#[tokio::test]
async fn large_recording_read_seeks_and_saves_only_the_requested_wav() {
    if Command::new("ffmpeg")
        .arg("-version")
        .output()
        .await
        .is_err()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.wav");
    generate(
        &path,
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=duration=600:sample_rate=16000",
            "-af",
            "volume=enable='lt(t,540)':volume=0",
        ],
    )
    .await;
    assert!(fs::metadata(&path).unwrap().len() > MAX_BYTES as u64);
    with_account_scope(account(dir.path()), async {
        let (tx, _rx) = mpsc::channel(8);
        let input = json!({"file_path":"long.wav","start_seconds":550,"end_seconds":551});
        let read =
            crate::tools::read::execute_bound_async(input, dir.path().to_str().unwrap(), None, tx)
                .await
                .unwrap();
        fs::remove_file(path).unwrap();
        let body = json!({"input":[{"type":"function_call_output","output":read["content"]}]});
        let result = expand(body, &model(&["audio"]), "openai-codex-responses").await;
        let parts = &result["input"][0]["output"];
        let summary = parts[0]["text"].as_str().unwrap();
        assert!(
            summary.contains("duration 600.00s") && summary.contains("start_seconds"),
            "{summary}"
        );
        assert!(parts[1]["text"]
            .as_str()
            .unwrap()
            .contains("550.00–551.00s"));
        let wav = STANDARD
            .decode(
                parts[2]["audio_url"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("data:audio/wav;base64,")
                    .unwrap(),
            )
            .unwrap();
        assert!((32000..32200).contains(&wav.len()));
        assert!(
            wav[200..].iter().any(|b| *b != 0),
            "must seek past the silent prefix"
        );
        assert!(fs::read_dir(root().unwrap()).unwrap().flatten().all(|f| f
            .metadata()
            .unwrap()
            .len()
            < 33000));
    })
    .await;
}

#[tokio::test]
async fn two_hour_video_samples_the_entire_timeline_within_deadline() {
    if Command::new("ffmpeg")
        .arg("-version")
        .output()
        .await
        .is_err()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.mp4");
    generate(
        &path,
        &[
            "-f",
            "lavfi",
            "-i",
            "color=red:s=96x72:r=1:d=7200",
            "-g",
            "10",
            "-c:v",
            "mpeg4",
        ],
    )
    .await;
    with_account_scope(account(dir.path()), async {
        let start = std::time::Instant::now();
        let block = from_path(&path).await.unwrap();
        let elapsed = start.elapsed();
        assert!(elapsed.as_secs_f64() < 30.0);
        fs::remove_file(path).unwrap();
        let body = expand(request(&block), &unknown(), "openai-codex-responses")
            .await
            .to_string();
        assert_eq!(body.matches("input_image").count(), 8);
        assert!(body.contains("450.000s") && body.contains("6750.000s"));
        eprintln!("7200s video captured in {elapsed:?}");
    })
    .await;
}

#[tokio::test]
async fn media_warning_deduplicates_across_turns_in_same_session() {
    let dir = tempfile::tempdir().unwrap();
    let session_a = format!("session-a-{}", Uuid::new_v4());
    let session_b = format!("session-b-{}", Uuid::new_v4());
    with_account_scope(account(dir.path()), async {
        let block = store(&root().unwrap(), "voice.mp3", b"ID3fixture", None).unwrap();

        let (tx1, mut rx1) = mpsc::channel(8);
        crate::native_engine::request_identity::TurnIdentity::new(Some(session_a.clone()), None)
            .scope(scope(tx1, None, async {
                let _ = expand(request(&block), &unknown(), "openai-codex-responses").await;
            }))
            .await;
        assert!(matches!(
            rx1.recv().await,
            Some(EngineEvent::MediaNotice(_))
        ));
        assert!(rx1.recv().await.is_none());

        // A second turn in the same session replaying the same historical media
        // must not re-emit the TUI MediaNotice.
        let (tx2, mut rx2) = mpsc::channel(8);
        crate::native_engine::request_identity::TurnIdentity::new(Some(session_a), None)
            .scope(scope(tx2, None, async {
                let _ = expand(request(&block), &unknown(), "openai-codex-responses").await;
            }))
            .await;
        assert!(rx2.recv().await.is_none());

        // A distinct session still receives its own warning once.
        let (tx3, mut rx3) = mpsc::channel(8);
        crate::native_engine::request_identity::TurnIdentity::new(Some(session_b), None)
            .scope(scope(tx3, None, async {
                let _ = expand(request(&block), &unknown(), "openai-codex-responses").await;
            }))
            .await;
        assert!(matches!(
            rx3.recv().await,
            Some(EngineEvent::MediaNotice(_))
        ));
        assert!(rx3.recv().await.is_none());
    })
    .await;
}

#[tokio::test]
async fn scanned_pdf_read_with_complete_ocr_skips_redundant_page_images() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = include_bytes!("../../../tests/fixtures/queue-text.pdf");
    let pdf_path = dir.path().join("decision.pdf");
    fs::write(&pdf_path, fixture).unwrap();
    with_account_scope(account(dir.path()), async {
        let complete_marker = pdf_marker(&pdf_path, fixture, None)(&json!({
            "content": "OCR extracted text from scanned page 1",
            "ocr_pages": 1,
            "partial": false
        }));
        let body = json!({
            "input": [{
                "type": "function_call_output",
                "output": format!("{complete_marker}\nOCR extracted text from scanned page 1")
            }]
        });
        let vision_model = model(&["text", "image"]);
        let projected = expand(body, &vision_model, "openai-responses")
            .await
            .to_string();
        assert!(!projected.contains("input_image"), "{projected}");
        assert!(!projected.contains("image not sent"), "{projected}");
        assert!(projected.contains("OCR extracted text from scanned page 1"));

        // When OCR is missing/partial, the vision model still receives page images
        // (or a single renderer notice if unavailable).
        let partial_marker = pdf_marker(&pdf_path, fixture, None)(&json!({
            "content": "",
            "ocr_pages": 0,
            "partial": true
        }));
        let partial_body = json!({
            "input": [{
                "type": "function_call_output",
                "output": partial_marker
            }]
        });
        let partial_projected = expand(partial_body, &vision_model, "openai-responses")
            .await
            .to_string();
        assert!(
            partial_projected.contains("input_image")
                || partial_projected.contains("image not sent"),
            "{partial_projected}"
        );
    })
    .await;
}

#[tokio::test]
async fn cached_ocr_png_is_reused_without_spawning_renderer() {
    let dir = tempfile::tempdir().unwrap();
    let digest = "a".repeat(64);
    let fake_png = b"\x89PNG\r\n\x1a\ncached-ocr-page";
    with_account_scope(account(dir.path()), async {
        let cache_dir = crate::runtime::resolve_default_data_dir()
            .unwrap()
            .join("cache")
            .join("ocr")
            .join(&digest);
        fs::create_dir_all(&cache_dir).unwrap();
        fs::write(cache_dir.join("p0001_dpi150.png"), fake_png).unwrap();
        let nonexistent = dir.path().join("does-not-exist.pdf");
        let bytes = sample::page(&nonexistent, &digest, 1).await.unwrap();
        assert_eq!(bytes, fake_png);
    })
    .await;
}

#[cfg(windows)]
#[tokio::test]
async fn windows_native_pdf_renderer_produces_png_without_ocr_worker() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = include_bytes!("../../../tests/fixtures/queue-text.pdf");
    let blob_path = dir.path().join("no_extension_blob");
    fs::write(&blob_path, fixture).unwrap();
    with_account_scope(account(dir.path()), async {
        let bytes = sample::page(&blob_path, &"0".repeat(64), 1).await.unwrap();
        assert!(bytes.starts_with(b"\x89PNG"), "expected PNG header");
        assert!(bytes.len() > 100, "expected non-trivial PNG payload");
    })
    .await;
}
