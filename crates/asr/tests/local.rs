//! See docs/local-asr.md for the fixture layout. No test fetches audio or models.
use deepseek_code_asr::{Engine, StreamEvent, TinyAsr, MODEL, TINYASR};
use std::{fs, path::PathBuf, time::Instant};

fn root() -> PathBuf {
    std::env::var_os("ASR_FIXTURES")
        .expect("set ASR_FIXTURES")
        .into()
}

fn read(id: &str) -> Vec<u8> {
    fs::read(root().join(format!("samples/{id}.wav"))).unwrap()
}

fn pcm(id: &str) -> Vec<f32> {
    let mut reader = hound::WavReader::new(std::io::Cursor::new(read(id))).unwrap();
    assert_eq!(
        (reader.spec().channels, reader.spec().sample_rate),
        (1, 16000)
    );
    reader
        .samples::<i16>()
        .map(|v| v.unwrap() as f32 / 32768.)
        .collect()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn only_known_models_and_languages_are_accepted_offline() {
    assert_eq!(Engine::from_model(MODEL).unwrap(), Engine::Whisper);
    assert_eq!(Engine::from_model(TINYASR).unwrap(), Engine::TinyAsr);
    assert!(Engine::from_model("../zh.tzf").is_err());
    let dir = tempfile::tempdir().unwrap();
    for engine in [Engine::Whisper, Engine::TinyAsr] {
        let error = runtime()
            .block_on(engine.recognize(dir.path(), vec![], Some("fr")))
            .unwrap_err();
        assert!(error.to_string().contains("language"));
    }
    assert!(TinyAsr::load(dir.path()).is_err());
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

fn compare(engine: Engine, dir: &str) {
    let rt = runtime();
    let path = root().join(dir);
    for lang in ["zh", "en"] {
        for i in 0..10 {
            let id = format!("{lang}{i:02}");
            let wav = read(&id);
            let start = Instant::now();
            let result = rt
                .block_on(engine.recognize(&path, wav, Some("auto")))
                .unwrap();
            println!(
                "{engine:?}\t{id}\t{}\t{}",
                start.elapsed().as_millis(),
                result.text
            );
            assert!(!result.text.trim().is_empty());
        }
    }
}

#[test]
#[ignore = "requires TinyASR weights and FLEURS WAVs"]
fn tinyasr_auto_corpus() {
    compare(Engine::TinyAsr, "weights");
}

#[test]
#[ignore = "requires Whisper weights and FLEURS WAVs"]
fn whisper_auto_corpus() {
    compare(Engine::Whisper, "whisper");
}

#[test]
#[ignore = "requires TinyASR weights and mixed FLEURS WAVs"]
fn mixed_turns_are_timed_and_inline_words_are_reported() {
    let rt = runtime();
    let dir = root().join("weights");
    let recognize = |id, lang| {
        rt.block_on(Engine::TinyAsr.recognize(&dir, read(id), lang))
            .unwrap()
    };
    let mixed = recognize("mixed", None);
    println!("{mixed:?}");
    let split = pcm("zh00").len() as f64 / 16000.;
    assert!(mixed
        .segments
        .iter()
        .any(|s| s.end <= split + 1. && s.text.contains("瑜伽")));
    assert!(mixed
        .segments
        .iter()
        .any(|s| s.start >= split && s.text.contains("traffic")));
    assert!(mixed.segments.windows(2).all(|s| s[0].end <= s[1].start));
    println!("inline: {}", recognize("inline", Some("auto")).text);
    assert!(recognize("en00", Some("en")).text.contains("traffic"));
    assert!(recognize("zh00", Some("zh")).text.contains("瑜伽"));
}

#[test]
#[ignore = "requires TinyASR weights and FLEURS WAVs"]
fn simultaneous_speakers_share_models_not_state() {
    let models = TinyAsr::load(&root().join("weights")).unwrap();
    assert!(models.session(Some("fr")).is_err());
    std::thread::scope(|scope| {
        for (id, expected) in [("zh00", "瑜伽"), ("en00", "traffic"), ("mixed", "traffic")] {
            let models = &models;
            scope.spawn(move || {
                let mut session = models.session(None).unwrap();
                let mut events = Vec::new();
                for chunk in pcm(id).chunks(317) {
                    events.extend(session.push(chunk).unwrap());
                }
                assert!(events
                    .iter()
                    .any(|e| matches!(e, StreamEvent::Partial(s) if !s.is_empty())));
                events.extend(session.finish().unwrap());
                let mut final_text = String::new();
                let mut provisional = String::new();
                let mut ends = vec![];
                for event in events {
                    match event {
                        StreamEvent::Commit(s) => final_text.push_str(&s),
                        StreamEvent::Partial(s) => provisional = s,
                        StreamEvent::Speaking => {}
                        StreamEvent::Eou { at, .. } => {
                            assert!(provisional.is_empty());
                            ends.push(at);
                        }
                    }
                }
                println!("{id}: {ends:?} {final_text}");
                assert!(!ends.is_empty() && final_text.contains(expected));
                if id == "mixed" {
                    assert!(ends.len() >= 2 && final_text.contains("瑜伽"));
                } else {
                    assert!(!final_text.contains(if id == "zh00" { "traffic" } else { "瑜伽" }));
                }
            });
        }
        let mut faulty = models.session(Some("en")).unwrap();
        faulty.push(&pcm("en00")[..32000]).unwrap();
        assert!(faulty.push(&[f32::NAN]).is_err());
        drop(faulty);
        let mut silent = models.session(None).unwrap();
        assert!(silent.push(&[0.; 16000]).unwrap().is_empty());
        assert!(silent.finish().unwrap().is_empty());
    });
}
