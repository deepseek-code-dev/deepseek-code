//! Long Chinese prompts with compact numeric ranges can lose alignment and
//! generate silence until the model's frame limit. Restart at natural pauses.

#[cfg(target_arch = "x86_64")]
mod batch;
#[cfg(target_arch = "x86_64")]
mod predictor;
#[cfg(target_arch = "x86_64")]
mod projection;
#[cfg(target_arch = "x86_64")]
mod waveform;

use anyhow::{ensure, Context, Result};
use candle_core::{safetensors, DType};
use rayon::prelude::*;
use regex::{Captures, Regex};
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use talechime_qwen3_tts::{
    tokenizer::TextTokenizer, Device, Language, Qwen3TTS, Speaker, SynthesisOptions,
};
use tokio_util::sync::CancellationToken;

pub(super) struct Model {
    workers: Vec<Qwen3TTS>,
    #[cfg(target_arch = "x86_64")]
    batch: Option<batch::Batch>,
}

impl Model {
    pub(super) fn from_pretrained(path: &str, device: Device) -> Result<Self> {
        // Single-token CPU projections are serial. Run independent passages on
        // the same Rayon pool; beyond four streams memory bandwidth dominates.
        let count = rayon::current_num_threads().min(4);
        if !device.is_cpu() || count == 1 {
            return Ok(Self {
                workers: vec![Qwen3TTS::from_pretrained(path, device)?],
                #[cfg(target_arch = "x86_64")]
                batch: None,
            });
        }

        // Qwen3TTS is Send but not Sync. Convert the pinned 0.6B weights once
        // so each worker gets private state but shares Candle's tensor storage.
        let dir = Path::new(path);
        let mut weights = safetensors::load(dir.join("model.safetensors"), &device)?;
        #[cfg(target_arch = "x86_64")]
        // Tensor clones share storage. Keep the original BF16 projections for
        // decode, but release the large text embedding before loading the codec.
        let checkpoint = projection::supported().then(|| {
            weights
                .iter()
                .filter(|(name, _)| {
                    name.starts_with("talker.model.layers.")
                        || name.starts_with("talker.model.norm.")
                        || name.starts_with("talker.codec_head.")
                        || name.starts_with("talker.code_predictor.")
                })
                .map(|(key, tensor)| (key.clone(), tensor.clone()))
                .collect()
        });
        for tensor in weights.values_mut() {
            *tensor = tensor.to_dtype(DType::F32)?;
        }
        let mut decoder =
            safetensors::load(dir.join("speech_tokenizer/model.safetensors"), &device)?;
        // Preset voices never encode reference audio.
        decoder.retain(|key, _| key.starts_with("decoder."));
        #[cfg(target_arch = "x86_64")]
        let batch = checkpoint
            .map(|bf16| batch::Batch::load(path, &weights, &bf16, &decoder))
            .transpose()?;
        let mut workers = Vec::with_capacity(count);
        for _ in 0..count {
            let tokenizer = TextTokenizer::from_pretrained(path)?;
            workers.push(Qwen3TTS::from_weights(
                &weights, &decoder, tokenizer, &device,
            )?);
        }
        Ok(Self {
            workers,
            #[cfg(target_arch = "x86_64")]
            batch,
        })
    }

    pub(super) fn synthesize(
        &mut self,
        text: String,
        language: Language,
        options: SynthesisOptions,
        cancel: &CancellationToken,
    ) -> Result<Vec<f32>> {
        #[cfg(target_arch = "x86_64")]
        let balanced =
            self.batch.is_some() && rayon::current_num_threads() >= projection::MAX_BATCH;
        #[cfg(not(target_arch = "x86_64"))]
        let balanced = false;
        let passages = passages(text, language, balanced);
        #[cfg(target_arch = "x86_64")]
        if let Some(batch) = &self.batch {
            // Long unbroken text is more likely to exceed the bounded decoder
            // window. Start it directly with the incremental streaming decoder.
            if passages.iter().all(|p| p.chars().count() <= 64) {
                let mut pcm =
                    batch.render(&self.workers[0], &passages, language, &options, cancel)?;
                if passages.len() > 1 {
                    shorten_silent_gaps(&mut pcm);
                }
                return Ok(pcm);
            }
        }
        let remaining = Mutex::new(options.max_length);
        render(&mut self.workers, &passages, cancel, |worker, text| {
            let mut options = options.clone();
            options.max_length = *remaining.lock().unwrap();
            ensure!(options.max_length > 0, "TTS frame limit reached");
            stream(worker, text, language, options, cancel, &remaining)
        })
    }
}

// Occasionally the model generates several seconds of near-zero audio before
// resuming mid-passage. Only shorten interior gaps with a peak below -60 dBFS
// for two seconds. Keep 400 ms on either side, including the original edges.
#[cfg(target_arch = "x86_64")]
fn shorten_silent_gaps(pcm: &mut Vec<f32>) {
    use talechime_qwen3_tts::SAMPLES_PER_FRAME as FRAME;
    let mut quiet = 0;
    let mut gaps = Vec::new();
    for (i, frame) in pcm.chunks_exact(FRAME).enumerate() {
        if frame.iter().all(|s| s.abs() < 0.001) {
            quiet += 1;
            continue;
        }
        if quiet >= 25 && i > quiet {
            gaps.push((i - quiet + 5) * FRAME..(i - 5) * FRAME);
        }
        quiet = 0;
    }
    for gap in gaps.into_iter().rev() {
        pcm.drain(gap);
    }
}

fn stream(
    worker: &Qwen3TTS,
    text: &str,
    language: Language,
    options: SynthesisOptions,
    cancel: &CancellationToken,
    remaining: &Mutex<usize>,
) -> Result<Vec<f32>> {
    let mut session = worker.synthesize_streaming(text, Speaker::Serena, language, options)?;
    let mut samples = Vec::new();
    let mut frames = 0;
    while let Some(chunk) = session.next_chunk_with_cancel(|| cancel.is_cancelled())? {
        let generated = session.frames_generated();
        charge_frames(remaining, generated - frames)?;
        frames = generated;
        samples.extend(chunk.samples);
    }
    Ok(samples)
}

// Streams can finish chunks concurrently. Never admit more than one request's
// frame limit, even if each session started with the full budget.
fn charge_frames(remaining: &Mutex<usize>, frames: usize) -> Result<()> {
    let mut left = remaining.lock().unwrap();
    *left = left
        .checked_sub(frames)
        .context("TTS frame limit reached")?;
    Ok(())
}

fn render<W: Send>(
    workers: &mut [W],
    passages: &[String],
    cancel: &CancellationToken,
    synthesize: impl Fn(&mut W, &str) -> Result<Vec<f32>> + Sync,
) -> Result<Vec<f32>> {
    ensure!(!cancel.is_cancelled(), "synthesis cancelled");
    if let [text] = passages {
        return synthesize(&mut workers[0], text);
    }
    // Start long passages first to reduce the final wait. Each job owns its
    // original output slot, and the queue lock is never held during inference.
    let mut output = vec![Vec::new(); passages.len()];
    let mut jobs: Vec<_> = passages.iter().zip(&mut output).collect();
    if workers.len() == 1 {
        jobs.reverse();
    } else {
        jobs.sort_by_key(|(text, _)| text.chars().count());
    }
    let jobs = Mutex::new(jobs);
    let count = workers.len().min(passages.len());
    workers[..count].par_iter_mut().try_for_each(|worker| {
        while !cancel.is_cancelled() {
            let Some((text, slot)) = jobs.lock().unwrap().pop() else {
                break;
            };
            *slot = synthesize(worker, text).inspect_err(|_| cancel.cancel())?;
        }
        Ok::<_, anyhow::Error>(())
    })?;
    ensure!(!cancel.is_cancelled(), "synthesis cancelled");
    Ok(output.concat())
}

fn passages(text: String, language: Language, balanced: bool) -> Vec<String> {
    if language != Language::Chinese {
        return vec![text];
    }
    if balanced && text.chars().nth(64).is_some() {
        let parts = balanced_passages(&spoken_units(&text));
        // Do not push an otherwise batchable input into the streaming fallback.
        if parts.iter().all(|p| p.chars().count() <= 64) {
            return parts;
        }
    }
    let mut passages = Vec::new();
    let mut start = 0;
    let mut length = 0;
    for (i, c) in text.char_indices() {
        if !c.is_whitespace() {
            length += 1;
        }
        // Keep short fragments together. Never cut through a number or a word.
        if (length >= 16 && matches!(c, '。' | '！' | '？' | '；' | '\n'))
            || (length >= 32 && c == '，')
        {
            let end = i + c.len_utf8();
            passages.push(spoken_units(text[start..end].trim()));
            start = end;
            length = 0;
        }
    }
    let rest = text[start..].trim();
    if !rest.is_empty() {
        passages.push(spoken_units(rest));
    }
    passages
}

// Measure after expanding units. A long passage can keep an entire weight
// scan running for just one lane. Prefer a sentence boundary; when the next
// clause would exceed the target, back up to the preceding comma instead.
fn balanced_passages(text: &str) -> Vec<String> {
    const TARGET: usize = 34;
    const MIN_CLAUSE: usize = 12;
    let mut parts = Vec::new();
    let mut remaining = text.chars().filter(|c| !c.is_whitespace()).count();
    let mut start = 0;
    let mut length = 0;
    let mut comma: Option<(usize, usize)> = None;
    let mut depth = 0usize;
    for (i, c) in text.char_indices() {
        if !c.is_whitespace() {
            length += 1;
            remaining -= 1;
        }
        match c {
            '（' | '(' | '“' | '「' => depth += 1,
            '）' | ')' | '”' | '」' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth != 0 {
            continue;
        }
        let end = i + c.len_utf8();
        let stop = matches!(c, '。' | '！' | '？' | '；' | '\n') || end == text.len();
        if !stop && c != '，' {
            continue;
        }
        if let Some((split, before)) = comma {
            if length > TARGET && (!stop || length - before >= MIN_CLAUSE) {
                parts.push(text[start..split].trim().to_owned());
                start = split;
                length -= before;
                comma = None;
            }
        }
        // Leave enough text for the next passage, even with repeated stops.
        if remaining < MIN_CLAUSE {
            continue;
        }
        if stop && length >= MIN_CLAUSE {
            parts.push(text[start..end].trim().to_owned());
            start = end;
            length = 0;
            comma = None;
        } else if c == '，' && length >= MIN_CLAUSE {
            comma = Some((end, length));
        }
    }
    let rest = text[start..].trim();
    if !rest.is_empty() {
        parts.push(rest.to_owned());
    }
    parts
}

fn spoken_units(text: &str) -> String {
    static QUANTITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?<a>-?[0-9]+(?:\.[0-9]+)?)(?:[–-](?<b>-?[0-9]+(?:\.[0-9]+)?))?(?<unit>℃|%)",
            r"|(?<from>[0-9]+)–(?<to>[0-9]+)"
        ))
        .unwrap()
    });
    QUANTITY
        .replace_all(text, |caps: &Captures<'_>| {
            let Some(unit) = caps.name("unit") else {
                return format!("{}到{}", &caps["from"], &caps["to"]);
            };
            let speak = |n: &str| match unit.as_str() {
                "℃" => format!("{}摄氏度", n.replace('-', "零下")),
                _ => format!("百分之{}", n.replace('-', "负")),
            };
            let first = speak(&caps["a"]);
            match caps.name("b") {
                Some(last) => format!("{first}到{}", speak(last.as_str())),
                None => first,
            }
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn only_shortens_long_interior_silence() {
        use talechime_qwen3_tts::SAMPLES_PER_FRAME as FRAME;
        let gap = |frames: usize| vec![0.0005; frames * FRAME];
        let mut normal = gap(30);
        for n in [24, 14, 14] {
            normal.push(0.001);
            normal.extend(gap(n + 1).into_iter().skip(1));
        }
        let voice = vec![-0.25; FRAME];
        let sample = |a, b| {
            [
                normal.clone(),
                voice.clone(),
                gap(a),
                voice.clone(),
                gap(b),
                voice.clone(),
                gap(30),
            ]
            .concat()
        };
        let mut pcm = sample(25, 90);
        shorten_silent_gaps(&mut pcm);
        assert_eq!(pcm, sample(10, 10));
    }

    #[test]
    fn renders_each_passage_once_and_restores_input_order() -> Result<()> {
        let texts = ["1", "333", "22", "4444"].map(str::to_owned);
        for count in [1, 2, 4] {
            let mut workers = vec![0; count];
            let audio = render(
                &mut workers,
                &texts,
                &CancellationToken::new(),
                |n, text| {
                    *n += 1;
                    Ok(vec![text.parse()?])
                },
            )?;
            assert_eq!(audio, [1., 333., 22., 4444.]);
            assert_eq!(workers.iter().sum::<usize>(), texts.len());
        }
        Ok(())
    }

    #[test]
    fn concurrent_chunks_share_one_frame_limit_and_stop_on_error() {
        let cancel = CancellationToken::new();
        let remaining = Mutex::new(120);
        let texts = ["一", "二", "三", "四"].map(str::to_owned);
        let result = render(&mut [(); 2], &texts, &cancel, |_, _| {
            charge_frames(&remaining, 50)?;
            Ok(vec![1.])
        });
        assert_eq!(result.unwrap_err().to_string(), "TTS frame limit reached");
        assert_eq!(*remaining.lock().unwrap(), 20);
        assert!(cancel.is_cancelled());
    }

    #[test]
    fn cancellation_skips_queued_passages_and_discards_partial_audio() {
        let cancel = CancellationToken::new();
        let texts = ["第一句", "第二句"].map(str::to_owned);
        let mut calls = [0];
        let result = render(&mut calls, &texts, &cancel, |n, _| {
            *n += 1;
            cancel.cancel();
            Ok(vec![1.])
        });
        assert!(result.is_err());
        assert_eq!(calls, [1]);
        assert!(render(&mut [()], &texts[..1], &cancel, |_, _| unreachable!()).is_err());
    }

    #[test]
    #[ignore = "requires local 0.6B CustomVoice weights and at least two CPU threads"]
    fn shared_weights_match_serial_pcm() -> Result<()> {
        let path = std::env::var("TTS_TEST_MODEL")?;
        let texts = ["武汉今天", "北部山区有小雨雪", "明天更冷", "请注意保暖"].map(str::to_owned);
        let probe = |model: &mut Qwen3TTS, text: &str| {
            let options = SynthesisOptions {
                seed: Some(42),
                max_length: 8,
                chunk_frames: 50,
                ..Default::default()
            };
            let mut session =
                model.synthesize_streaming(text, Speaker::Serena, Language::Chinese, options)?;
            Ok(session.next_chunk()?.context("no samples")?.samples)
        };
        let cancel = CancellationToken::new();
        let serial = Qwen3TTS::from_pretrained(&path, Device::Cpu)?;
        let expected = render(&mut [serial], &texts, &cancel, probe)?;
        let mut model = Model::from_pretrained(&path, Device::Cpu)?;
        assert!(model.workers.len() > 1);
        let actual = render(&mut model.workers, &texts, &cancel, probe)?;
        assert!(actual == expected, "parallel PCM differs from serial");
        Ok(())
    }

    #[test]
    fn speaks_signed_temperatures_and_both_ends_of_ranges() {
        assert_eq!(
            spoken_units("12 月 14 日，3℃ 到 -1℃，湿度 65–95%，北风 3–4 级。"),
            "12 月 14 日，3摄氏度 到 零下1摄氏度，湿度 百分之65到百分之95，北风 3到4 级。"
        );
        assert_eq!(spoken_units("-2.5–0℃"), "零下2.5摄氏度到0摄氏度");
        assert_eq!(
            spoken_units("2026-12-14，Rust 1.90"),
            "2026-12-14，Rust 1.90"
        );
    }

    #[test]
    fn restarts_at_natural_pauses_without_losing_the_last_clause() {
        let heading = "武汉今天（12 月 14 日，周一）正处在一轮寒潮雨雪过程中：";
        let sentence = "今晚天气会明显变差：全市转为大雪到暴雪，南部还会出现冻雨或冰粒。";
        let ending = "注意安全";
        let text = format!("{heading}\r\n\r\n{sentence}\n\n{ending}");
        assert_eq!(
            passages(text, Language::Chinese, false),
            [heading, sentence, ending]
        );
        let clause = "雪".repeat(32);
        let text = format!("{clause}，{ending}");
        let parts = passages(text.clone(), Language::Chinese, false);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts.concat(), text);
    }

    #[test]
    fn balances_spoken_units_at_commas_outside_parentheses() {
        let heading = "周末天气（1 月 5 日，周日）的最新情况：";
        let forecast = "早晨多云，沿海地区可能会有短时降雨，最高气温 7℃，最低 -2℃，湿度 50–80%，西南风 2–3 级、阵风 4–5 级。";
        let text = format!("{heading}\r\n\r\n{forecast}");
        let parts = passages(text, Language::Chinese, true);
        assert_eq!(
            parts,
            [
                heading,
                "早晨多云，沿海地区可能会有短时降雨，最高气温 7摄氏度，",
                "最低 零下2摄氏度，湿度 百分之50到百分之80，",
                "西南风 2到3 级、阵风 4到5 级。",
            ]
        );
        let quoted = format!(
            "{}（日期，星期）{}，{}。",
            "晴".repeat(22),
            "雨".repeat(9),
            "雪".repeat(16)
        );
        let parts = balanced_passages(&quoted);
        assert_eq!(parts.len(), 2);
        assert!(parts[0].contains("（日期，星期）"));
        assert_eq!(parts.concat(), quoted);
    }

    #[test]
    fn keeps_short_endings_and_falls_back_for_an_oversized_passage() {
        for ending in ["。注意！", "，雨，雪。", "！？？\n"] {
            let text = format!("{}{ending}", "晴".repeat(34));
            assert_eq!(balanced_passages(&text), [text.trim()]);
        }
        let text = format!("（{}，{}）。", "晴".repeat(35), "雪".repeat(35));
        let original = passages(text.clone(), Language::Chinese, false);
        assert_eq!(original.len(), 2);
        assert_eq!(passages(text, Language::Chinese, true), original);
    }

    #[test]
    fn leaves_short_fragments_english_and_unbroken_words_together() {
        for (text, language) in [
            ("请注意！不要开车。".to_owned(), Language::Chinese),
            (
                "Rust 1.90, 65–95%.\nNext line.".to_owned(),
                Language::English,
            ),
            ("晴".repeat(500), Language::Chinese),
        ] {
            for balanced in [true, false] {
                assert_eq!(passages(text.clone(), language, balanced), [text.clone()]);
            }
        }
    }
}
