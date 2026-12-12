use super::{
    delivery::{Part, Route},
    *,
};
use crate::{
    native_engine::provider_manager::ModelConfig,
    runtime::{with_account_scope, AccountScope},
};

mod defaults;

fn model(types: &[&str]) -> ModelConfig {
    serde_json::from_value(json!({"id":"fixture","name":"fixture","enabled":true,"supports_web_search":false,"input":types,"catalog_input":["text","audio","pdf","video","image"]})).unwrap()
}

fn data(mime: &str) -> Part {
    Part::Data {
        mime: mime.into(),
        name: "x.pdf".into(),
        bytes: vec![0, 1, 2],
    }
}

#[test]
fn codex_and_responses_exact_json() {
    for route in [Route::Responses, Route::Codex] {
        assert_eq!(
            route.encode(data("audio/mpeg")),
            json!({"type":"input_audio","audio_url":"data:audio/mpeg;base64,AAEC"})
        );
        assert_eq!(
            route.encode(data("audio/wav")),
            json!({"type":"input_audio","audio_url":"data:audio/wav;base64,AAEC"})
        );
    }
    assert_eq!(
        Route::Codex.encode(data("image/png")),
        json!({"type":"input_image","image_url":"data:image/png;base64,AAEC"})
    );
    assert_eq!(
        Route::Responses.encode(data("application/pdf")),
        json!({"type":"input_file","filename":"x.pdf","file_data":"data:application/pdf;base64,AAEC"})
    );
}

#[test]
fn chat_exact_json() {
    assert_eq!(
        Route::Chat.encode(data("audio/mpeg")),
        json!({"type":"input_audio","input_audio":{"format":"mp3","data":"AAEC"}})
    );
    assert_eq!(
        Route::Chat.encode(data("application/pdf")),
        json!({"type":"file","file":{"filename":"x.pdf","file_data":"data:application/pdf;base64,AAEC"}})
    );
}

#[test]
fn anthropic_exact_json() {
    assert_eq!(
        Route::Anthropic.encode(data("application/pdf")),
        json!({"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"AAEC"}})
    );
}

#[test]
fn gemini_video_exact_json() {
    assert_eq!(
        Route::Gemini.encode(data("video/mp4")),
        json!({"inlineData":{"mimeType":"video/mp4","data":"AAEC"}})
    );
}

#[test]
fn sniff_and_enforce_storage_limits() {
    assert_eq!(detect(b"RIFF1234WAVE"), Some("audio/wav"));
    assert_eq!(detect(b"0000ftypM4A "), Some("audio/mp4"));
    assert_eq!(detect(b"0000ftypisom"), Some("video/mp4"));
    assert_eq!(detect(b"not a pdf"), None);
    let dir = tempfile::tempdir().unwrap();
    assert!(store(dir.path(), "large", &vec![0; MAX_BYTES + 1], None)
        .unwrap_err()
        .to_string()
        .contains("16 MiB"));
    let b = store(
        dir.path(),
        "clip",
        b"0000ftypisom",
        Some(&json!({"start_seconds":1,"end_seconds":300,"fps":4})),
    )
    .unwrap();
    let snapshot: Snapshot = serde_json::from_slice(
        &fs::read(
            dir.path()
                .join(format!("{}.json", b["source"]["id"].as_str().unwrap())),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(snapshot.segment(400.).unwrap(), (1., 61., 12));
    assert!(snapshot.segment(0.5).is_err());
}

#[tokio::test]
async fn persisted_reference_survives_resume_model_switch_and_compacted_history() {
    let dir = tempfile::tempdir().unwrap();
    let scope = AccountScope {
        data_dir: dir.path().into(),
        confined: false,
    };
    with_account_scope(scope,async {
        let bytes=b"RIFF1234WAVEabcd";
        let encoded=STANDARD.encode(bytes);
        let input=json!([{"type":"input_audio","input_audio":{"data":encoded,"format":"wav"}}]);
        let blocks=crate::runtime::normalize_user_content(&input).unwrap();
        let _again=crate::runtime::normalize_user_content(&input).unwrap();
        assert_eq!(fs::read_dir(root().unwrap()).unwrap().flatten().filter(|e|e.path().extension().is_none()).count(),1);
        let stored=serde_json::to_string(&blocks).unwrap();
        assert!(!stored.contains(&encoded));
        let restored:Value=serde_json::from_str(&stored).unwrap();
        let token=marker(&restored[0]).unwrap();
        let body=json!({"input":[{"type":"compaction","encrypted_content":"opaque"},{"role":"user","content":[{"type":"input_text","text":token}]},{"type":"function_call_output","call_id":"c","output":token}]});
        let enabled=expand(body.clone(),&model(&["text","audio"]),"openai-codex-responses").await;
        assert_eq!(enabled["input"][0],body["input"][0]);
        let expected=json!({"type":"input_audio","audio_url":format!("data:audio/wav;base64,{encoded}")});
        assert_eq!(enabled["input"][1]["content"][1],expected);
        assert_eq!(enabled["input"][2]["output"][1],expected);
        let text=model(&["text"]);
        assert_eq!(text.accepts("audio"),Some(false));
        let switched=expand(body,&text,"openai-codex-responses").await.to_string();
        assert!(!switched.contains(&encoded));
        assert!(switched.contains("16 bytes") && switched.contains("duration"));
        let anthropic=expand(json!({"messages":[{"role":"user","content":[{"type":"tool_result","content":token}]}]}),&model(&["audio"]),"anthropic-messages").await;
        assert!(!anthropic.to_string().contains(&encoded));
        let gemini=expand(json!({"contents":[{"role":"user","parts":[{"functionResponse":{"response":{"result":token}}}]}]}),&model(&["audio"]),"google-generative-ai").await;
        assert_eq!(gemini["contents"][0]["parts"][0]["functionResponse"]["parts"],json!([{"inlineData":{"mimeType":"audio/wav","data":encoded}}]));
    }).await;
}

#[tokio::test]
async fn chat_keeps_tool_groups_adjacent_and_moves_media_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let scope = AccountScope {
        data_dir: dir.path().into(),
        confined: false,
    };
    with_account_scope(scope, async {
        let wav = b"RIFF1234WAVEabcd";
        let block = store(&root().unwrap(), "test.bin", wav, Some(&json!({}))).unwrap();
        let token = marker(&block).unwrap();
        let chat = json!({"messages":[
            {"role":"assistant","content":token},
            {"role":"tool","tool_call_id":"a","content":token},
            {"role":"tool","tool_call_id":"b","content":"plain"},
            {"role":"assistant","content":"done"}
        ]});
        let body = expand(chat.clone(), &model(&["audio"]), "openai-completions").await;
        let rows = body["messages"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0], chat["messages"][0]);
        assert_eq!(rows[1]["tool_call_id"], "a");
        assert_eq!(rows[2], chat["messages"][2]);
        assert_eq!(rows[3]["role"], "user");
        assert_eq!(
            rows[3]["content"][1],
            json!({
                "type":"input_audio", "input_audio":{"data":STANDARD.encode(wav),"format":"wav"}
            })
        );
        assert_eq!(rows[4], chat["messages"][3]);
        assert_eq!(body.to_string().matches(&STANDARD.encode(wav)).count(), 1);
        let fallback = expand(chat, &model(&["text"]), "openai-completions").await;
        assert_eq!(fallback["messages"].as_array().unwrap().len(), 4);
        assert!(fallback["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("test.bin"));
        assert!(!fallback.to_string().contains(&STANDARD.encode(wav)));
    })
    .await;
}

#[tokio::test]
async fn non_native_audio_is_wav_or_a_recoverable_note() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audio.flac");
    let output = tokio::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=0.5",
            "-c:a",
            "flac",
        ])
        .arg(&path)
        .output()
        .await;
    let bytes = match output {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Ok(output) if output.status.success() => Some(fs::read(path).unwrap()),
        result => panic!("Cannot create FLAC: {result:?}"),
    };
    let scope = AccountScope {
        data_dir: dir.path().into(),
        confined: false,
    };
    with_account_scope(scope, async {
        for sample in bytes.iter().map(Vec::as_slice).chain([b"fLaC".as_slice()]) {
            let block = store(&root().unwrap(), "audio.bin", sample, None).unwrap();
            let request = json!({"input":[{"role":"user","content":marker(&block).unwrap()}]});
            let body = expand(request, &model(&["audio"]), "openai-codex-responses").await;
            let parts = &body["input"][0]["content"];
            if sample.len() == 4 {
                let text = parts.to_string();
                assert!(text.contains("Install ffmpeg") && text.contains("audio.bin"));
                assert!(!text.contains("base64"));
            } else {
                let url = parts[2]["audio_url"].as_str().unwrap();
                let wav = STANDARD
                    .decode(url.strip_prefix("data:audio/wav;base64,").unwrap())
                    .unwrap();
                assert_eq!(detect(&wav), Some("audio/wav"));
                assert_eq!(
                    u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize,
                    wav.len() - 8
                );
            }
        }
    })
    .await;
}

#[tokio::test]
async fn video_delivery_uses_capabilities_and_preserves_the_requested_segment() {
    use tokio::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("clip.mp4");
    let fixture = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "color=blue:s=120x90:r=10:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=2",
            "-c:v",
            "mpeg4",
            "-threads",
            "1",
            "-c:a",
            "aac",
        ])
        .arg(&clip)
        .output()
        .await;
    let bytes = match fixture {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => b"0000ftypisom".to_vec(),
        Ok(output) if output.status.success() => fs::read(&clip).unwrap(),
        result => panic!("Cannot create test media: {result:?}"),
    };
    with_account_scope(AccountScope {data_dir: dir.path().into(), confined:false}, async {
        let block=store(&root().unwrap(), "fixture.dat", &bytes,None).unwrap();
        let token=marker(&block).unwrap();
        let native=expand(json!({"contents":[{"role":"user","parts":[{"text":token}]}]}), &model(&["video"]),"google-generative-ai").await;
        assert_eq!(native["contents"][0]["parts"][1],json!({"inlineData":{"mimeType":"video/mp4","data":STANDARD.encode(&bytes)}}));
        let args = json!({"start_seconds":0.5,"end_seconds":1.5,"fps":2});
        let selected=store(&root().unwrap(), "fixture.dat", &bytes,Some(&args)).unwrap();
        let body=json!({"input":[{"type":"function_call_output","output":marker(&selected).unwrap()}]});
        let projected=expand(body.clone(),&model(&["image","audio"]),"openai-codex-responses").await;
        let text=projected.to_string();
        if !clip.exists() || Command::new("ffprobe").arg("-version").output().await.is_err() {
            assert!(text.contains("Install ffmpeg") && text.contains("fixture.dat"));
            return;
        }
        assert!(text.contains("0.750s") && text.contains("1.250s") && text.contains("has audio: true"));
        assert_eq!(text.matches("data:image/jpeg;base64,").count(),2);
        assert_eq!(text.matches("data:audio/wav;base64,").count(),1);
        let audio=expand(body.clone(),&model(&["audio"]),"openai-codex-responses").await.to_string();
        assert!(audio.contains("input_audio") && !audio.contains("input_image"));
        let note=expand(body,&model(&["text"]),"openai-codex-responses").await.to_string();
        assert!(note.contains("duration 2.00s") && note.contains("bytes") && !note.contains("base64"));
        let default=expand(json!({"input":[{"role":"user","content":token}]}),&model(&["image"]),"openai-codex-responses").await.to_string();
        assert_eq!(default.matches("input_image").count(),8);
        assert!(!default.contains("input_audio"));
    }).await;
}

#[cfg(unix)]
#[tokio::test]
async fn decoder_rejects_oversized_output_and_cancels_with_the_caller() {
    use tokio::process::Command;
    let err = sample::run(Command::new("yes"), 1024).await.unwrap_err();
    assert!(err.to_string().contains("exceeds 1024"));
    let mut command = Command::new("sleep");
    command.arg("15");
    assert!(tokio::time::timeout(
        std::time::Duration::from_millis(50),
        sample::run(command, 512)
    )
    .await
    .is_err());
}

#[tokio::test]
async fn pdf_text_only_and_video_note_without_vision() {
    let dir = tempfile::tempdir().unwrap();
    with_account_scope(AccountScope{data_dir:dir.path().into(),confined:false},async {
        let pdf=store(&root().unwrap(),"notes.bin",include_bytes!("../../tests/fixtures/queue-text.pdf"),None).unwrap();
        let video=store(&root().unwrap(),"clip.mp4",b"0000ftypisom",None).unwrap();
        let body=json!({"messages":[{"role":"user","content":[{"type":"text","text":marker(&pdf).unwrap()},{"type":"text","text":marker(&video).unwrap()}]}]});
        let mut force=model(&["text","pdf"]);force.pdf_text_only=true;
        for config in [force,model(&["text"])] {
            let fallback=expand(body.clone(),&config,"openai-completions").await.to_string();
            assert!(fallback.contains("PDF_QUEUE_CODE_7391"),"{fallback}");
            assert!(fallback.contains("clip.mp4") && fallback.contains("video/mp4") && !fallback.contains(";base64,"));
        }
    }).await;
}
