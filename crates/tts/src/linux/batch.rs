//! Batch only passages in this request. Share each projection's weight scan
//! while keeping independent talker histories, RNGs and stopping points.

use super::{
    predictor::{Predictor, TalkerDecoder},
    projection::{Projection, MAX_BATCH},
    stream,
    waveform::Waveform,
};
use anyhow::{ensure, Context, Result};
use candle_core::{DType, Device, Tensor};
use ring::rand::{SecureRandom, SystemRandom};
use std::{collections::HashMap, sync::Mutex};
use talechime_qwen3_tts::{
    codec_tokens::{CODEC_BOS, CODEC_EOS, CODEC_VOCAB_SIZE},
    generation::{self, GenerationConfig, SamplingContext, SuppressionMask},
    models::{AnyKVCache, TalkerModel},
    tokenizer::TextTokenizer,
    Language, Qwen3TTS, Speaker, SynthesisOptions,
};
use tokio_util::sync::CancellationToken;

// Bound full-passage waveform maps; use streaming for unusually long speech.
const MAX_DECODE_FRAMES: usize = 224;

// TaleChime 0.4.1's unseeded draws stay below 0.06 over our frame budget.
// Use its seeded PCG independently per passage, preserving explicit seeds
// and the existing single-passage path.
fn passage_seed(seed: Option<u64>, passages: usize) -> Result<Option<u64>> {
    if seed.is_some() || passages <= 1 {
        return Ok(seed);
    }
    let mut bytes = [0; 8];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("cannot seed TTS sampling"))?;
    Ok(Some(u64::from_ne_bytes(bytes)))
}

pub(super) struct Batch {
    tokenizer: TextTokenizer,
    talker: TalkerModel,
    decoder: TalkerDecoder,
    predictor: Predictor,
    waveform: Waveform,
    suppression: SuppressionMask,
    pad: Tensor,
}

struct Passage {
    index: usize,
    cache: Vec<AnyKVCache>,
    offset: usize,
    trailing: Tensor,
    rng: SamplingContext,
    penalty: Tensor,
    token: u32,
    hidden: Tensor,
    frames: Vec<Vec<u32>>,
}

struct Prompt {
    cache: Vec<AnyKVCache>,
    offset: usize,
    hidden: Tensor,
    logits: Tensor,
}

impl Batch {
    pub(super) fn load(
        path: &str,
        weights: &HashMap<String, Tensor>,
        checkpoint: &HashMap<String, Tensor>,
        codec: &HashMap<String, Tensor>,
    ) -> Result<Self> {
        let talker = TalkerModel::from_weights(weights, &Device::Cpu)?;
        Ok(Self {
            tokenizer: TextTokenizer::from_pretrained(path)?,
            pad: talker.get_tts_pad_embed()?,
            talker,
            decoder: TalkerDecoder::load(checkpoint)?,
            predictor: Predictor::load(weights, checkpoint)?,
            waveform: Waveform::load(codec)?,
            suppression: generation::build_suppression_mask(
                CODEC_VOCAB_SIZE,
                CODEC_EOS,
                &Device::Cpu,
            )?,
        })
    }

    pub(super) fn render(
        &self,
        fallback: &Qwen3TTS,
        texts: &[String],
        language: Language,
        options: &SynthesisOptions,
        cancel: &CancellationToken,
    ) -> Result<Vec<f32>> {
        self.generate(
            fallback,
            texts,
            language,
            options,
            cancel,
            options.max_length,
        )
    }

    fn generate(
        &self,
        fallback: &Qwen3TTS,
        texts: &[String],
        language: Language,
        options: &SynthesisOptions,
        cancel: &CancellationToken,
        mut remaining: usize,
    ) -> Result<Vec<f32>> {
        let config = options.to_gen_config();
        // Batched projections share a single weight scan, unlike independent
        // streaming workers. Extra passages need KV state, not more models.
        let capacity = rayon::current_num_threads().min(MAX_BATCH);
        let mut jobs: Vec<_> = (0..texts.len()).collect();
        jobs.sort_by_key(|&i| texts[i].chars().count());
        let mut output = vec![Vec::new(); texts.len()];
        let mut active = Vec::new();
        while !jobs.is_empty() || !active.is_empty() {
            while active.len() < capacity && !jobs.is_empty() {
                ensure!(!cancel.is_cancelled(), "synthesis cancelled");
                let first = jobs.len().saturating_sub(capacity - active.len());
                let ids = jobs[first..]
                    .iter()
                    .rev()
                    .map(|&i| self.tokenizer.encode(&texts[i]))
                    .collect::<Result<Vec<_>>>()?;
                let prompts = self.prefill(&ids, language, cancel)?;
                for ((i, ids), prompt) in jobs.drain(first..).rev().zip(ids).zip(prompts) {
                    ensure!(!cancel.is_cancelled(), "synthesis cancelled");
                    let seed = passage_seed(options.seed, texts.len())?;
                    let p = self.start(i, &ids, prompt, &config, seed)?;
                    if Some(p.token) != config.eos_token_id {
                        active.push(p);
                    }
                }
            }
            if active.is_empty() {
                continue;
            }
            ensure!(!cancel.is_cancelled(), "synthesis cancelled");
            remaining = remaining
                .checked_sub(active.len())
                .context("TTS frame limit reached")?;
            // Enter the existing pool once per frame, not once per projection.
            rayon::scope(|_| self.advance(&mut active, &config, cancel))?;

            for i in (0..active.len()).rev() {
                let p = &active[i];
                let done =
                    Some(p.token) == config.eos_token_id || p.frames.len() == options.max_length;
                if !done && p.frames.len() < MAX_DECODE_FRAMES {
                    continue;
                }
                ensure!(!cancel.is_cancelled(), "synthesis cancelled");
                let p = active.swap_remove(i);
                output[p.index] = if done {
                    rayon::scope(|_| self.waveform.decode(&p.frames, cancel))?
                } else {
                    // Restart only this outlier in the bounded streaming decoder,
                    // rather than cutting its history or allocating an unbounded WAV.
                    let budget = Mutex::new(remaining + p.frames.len());
                    let mut retry = options.clone();
                    retry.seed = passage_seed(options.seed, texts.len())?;
                    let samples =
                        stream(fallback, &texts[p.index], language, retry, cancel, &budget)?;
                    remaining = budget.into_inner().unwrap();
                    samples
                };
            }
        }
        ensure!(!cancel.is_cancelled(), "synthesis cancelled");
        Ok(output.concat())
    }

    fn prefill(
        &self,
        ids: &[Vec<u32>],
        language: Language,
        cancel: &CancellationToken,
    ) -> Result<Vec<Prompt>> {
        if ids.len() > 1
            && ids.iter().all(|id| !id.is_empty())
            && self.predictor.supports_batched_prefill()
        {
            return rayon::scope(|_| self.shared_prefill(ids, language, cancel));
        }
        ids.iter()
            .map(|id| {
                ensure!(!cancel.is_cancelled(), "synthesis cancelled");
                let mut cache = self.talker.new_kv_caches(0);
                let (hidden, logits) =
                    self.talker
                        .prefill_custom_voice(id, Speaker::Serena, language, &mut cache)?;
                let offset = hidden.dim(1)?;
                Ok(Prompt {
                    cache,
                    offset,
                    hidden: hidden.narrow(1, offset - 1, 1)?,
                    logits,
                })
            })
            .collect()
    }

    fn shared_prefill(
        &self,
        ids: &[Vec<u32>],
        language: Language,
        cancel: &CancellationToken,
    ) -> Result<Vec<Prompt>> {
        // Without text, CustomVoice stops just before the first text token.
        // The role, language and voice are identical within this request.
        let mut prefix = self.talker.new_kv_caches(0);
        let (hidden, _) =
            self.talker
                .prefill_custom_voice(&[], Speaker::Serena, language, &mut prefix)?;
        let len = hidden.dim(1)?;
        ensure!(!cancel.is_cancelled(), "synthesis cancelled");
        let mut caches = ids
            .iter()
            .map(|_| self.talker.new_kv_caches(0))
            .collect::<Vec<_>>();
        // A zero-length append returns the full prefix without advancing it.
        // CPU concat caches share those tensors but append independently.
        let empty = Tensor::zeros((1, 8, 0, 128), DType::F32, &Device::Cpu)?;
        for (layer, kv) in prefix.iter_mut().enumerate() {
            let (k, v) = kv.update(&empty, &empty)?;
            for cache in &mut caches {
                cache[layer].update(&k, &v)?;
            }
        }
        let bos = self.talker.get_codec_embedding(CODEC_BOS)?;
        let inputs = ids
            .iter()
            .map(|id| -> Result<_> {
                Ok(self
                    .talker
                    .get_projected_text_embeddings(&id[..1])?
                    .add(&bos)?)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut states = caches
            .iter_mut()
            .map(|cache| (len, cache.as_mut_slice()))
            .collect::<Vec<_>>();
        // This token was part of a multi-position GEMM in the original model.
        let (hidden, logits) =
            self.decoder
                .step(Tensor::cat(&inputs, 0)?, &mut states, Projection::prefill)?;
        caches
            .into_iter()
            .enumerate()
            .map(|(i, cache)| {
                Ok(Prompt {
                    cache,
                    offset: len + 1,
                    hidden: hidden.narrow(0, i, 1)?,
                    logits: logits.narrow(0, i, 1)?,
                })
            })
            .collect()
    }

    fn start(
        &self,
        index: usize,
        ids: &[u32],
        prompt: Prompt,
        config: &GenerationConfig,
        seed: Option<u64>,
    ) -> Result<Passage> {
        let eos = self.talker.get_tts_eos_embed()?;
        let trailing = if ids.len() > 1 {
            Tensor::cat(
                &[self.talker.get_projected_text_embeddings(&ids[1..])?, eos],
                1,
            )?
        } else {
            eos
        };
        let mut p = Passage {
            index,
            cache: prompt.cache,
            offset: prompt.offset,
            trailing,
            rng: SamplingContext::new(seed),
            penalty: Tensor::zeros((1, CODEC_VOCAB_SIZE), DType::F32, &Device::Cpu)?,
            token: 0,
            hidden: prompt.hidden,
            frames: Vec::new(),
        };
        self.sample(&mut p, prompt.logits, config)?;
        Ok(p)
    }

    fn advance(
        &self,
        active: &mut [Passage],
        config: &GenerationConfig,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let inputs = active
            .iter()
            .map(|p| {
                let embed = self.talker.get_codec_embedding(p.token)?;
                Ok(Tensor::cat(&[&p.hidden, &embed], 1)?)
            })
            .collect::<Result<Vec<_>>>()?;
        let (codes, summed) = self.predictor.frame(&inputs)?;
        ensure!(!cancel.is_cancelled(), "synthesis cancelled");

        let mut text = Vec::with_capacity(active.len());
        let mut states = Vec::with_capacity(active.len());
        for (p, acoustic) in active.iter_mut().zip(codes) {
            let frame = p.frames.len();
            p.frames
                .push(std::iter::once(p.token).chain(acoustic).collect());
            text.push(if frame < p.trailing.dim(1)? {
                p.trailing.narrow(1, frame, 1)?
            } else {
                self.pad.clone()
            });
            states.push((p.offset, p.cache.as_mut_slice()));
        }
        let input = summed.add(&Tensor::cat(&text, 0)?)?;
        let (hidden, logits) = self.decoder.step(input, &mut states, Projection::forward)?;
        for (i, p) in active.iter_mut().enumerate() {
            p.offset += 1;
            p.hidden = hidden.narrow(0, i, 1)?;
            self.sample(p, logits.narrow(0, i, 1)?, config)?;
        }
        Ok(())
    }

    fn sample(&self, p: &mut Passage, logits: Tensor, config: &GenerationConfig) -> Result<()> {
        let logits = generation::apply_repetition_penalty_with_mask(
            &logits.squeeze(1)?,
            &p.penalty,
            config.repetition_penalty,
        )?;
        let mut logits = generation::apply_token_suppression_with_mask(&logits, &self.suppression)?;
        if p.frames.len() < config.min_new_tokens {
            if let Some(eos) = config.eos_token_id {
                let i = eos as usize;
                let suppressed = Tensor::new(&[[f32::NEG_INFINITY]], &Device::Cpu)?;
                logits = logits.slice_assign(&[0..1, i..i + 1], &suppressed)?;
            }
        }
        p.token = generation::sample(&logits, config, &mut p.rng)?
            .reshape(())?
            .to_scalar()?;
        let i = p.token as usize;
        p.penalty = p
            .penalty
            .slice_assign(&[0..1, i..i + 1], &Tensor::new(&[[1f32]], &Device::Cpu)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::{projection, Model};
    use std::time::Instant;

    #[test]
    fn seeds_only_implicit_multi_passage_sampling() -> Result<()> {
        assert_eq!(passage_seed(None, 1)?, None);
        for n in [1, 2, MAX_BATCH + 1] {
            for seed in [0, 42, u64::MAX] {
                assert_eq!(passage_seed(Some(seed), n)?, Some(seed));
            }
        }
        assert!(passage_seed(None, 2)?.is_some());
        Ok(())
    }

    fn check_prompt_states(batch: &Batch, cancel: &CancellationToken) -> Result<()> {
        let empty = Tensor::zeros((1, 8, 0, 128), DType::F32, &Device::Cpu)?;
        let check = |a: &Tensor, b: &Tensor| -> Result<()> {
            assert_eq!(a.dims(), b.dims());
            let bits = |t: &Tensor| -> Result<_> {
                Ok(t.flatten_all()?
                    .to_vec1::<f32>()?
                    .into_iter()
                    .map(f32::to_bits))
            };
            assert!(
                bits(a)?.eq(bits(b)?),
                "prompt state differs from serial prefill"
            );
            Ok(())
        };
        for (lang, texts) in [
            (Language::Chinese, ["武汉今天", "明天更冷", "武汉明天"]),
            (Language::English, ["Snow today", "Ice", "Snow tomorrow"]),
        ] {
            let ids = texts
                .iter()
                .map(|s| batch.tokenizer.encode(s))
                .collect::<Result<Vec<_>>>()?;
            let prompts = batch.prefill(&ids, lang, cancel)?;
            assert_eq!(prompts.len(), ids.len());
            for (mut prompt, id) in prompts.into_iter().zip(&ids) {
                let mut reference = batch
                    .prefill(std::slice::from_ref(id), lang, cancel)?
                    .pop()
                    .unwrap();
                assert_eq!(prompt.offset, reference.offset);
                assert_eq!(prompt.cache.len(), reference.cache.len());
                check(&prompt.hidden, &reference.hidden)?;
                check(&prompt.logits, &reference.logits)?;
                for (a, b) in prompt.cache.iter_mut().zip(&mut reference.cache) {
                    let (k, v) = a.update(&empty, &empty)?;
                    let (rk, rv) = b.update(&empty, &empty)?;
                    assert_eq!(k.dim(2)?, prompt.offset);
                    check(&k, &rk)?;
                    check(&v, &rv)?;
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires 0.6B weights, AVX2/FMA and ten CPU threads"]
    fn batched_predictor_matches_streaming_pcm() -> Result<()> {
        ensure!(projection::supported() && rayon::current_num_threads() >= MAX_BATCH);
        let path = std::env::var("TTS_TEST_MODEL")?;
        let model = Model::from_pretrained(&path, Device::Cpu)?;
        let batch = model.batch.as_ref().context("missing batch engine")?;
        let texts = [
            "武汉今天",
            "北部山区有小雨雪",
            "明天更冷",
            "请注意保暖",
            "风雪",
            "大雪转阴",
            "能见度降低",
            "最低气温零下四摄氏度",
            "出门注意防滑",
            "今晚有冻雨",
            "路面容易结冰",
        ]
        .map(str::to_owned);
        let options = SynthesisOptions {
            seed: Some(42),
            max_length: 8,
            chunk_frames: 50,
            ..Default::default()
        };
        let cancel = CancellationToken::new();
        check_prompt_states(batch, &cancel)?;
        let lang = Language::Chinese;
        let budget = Mutex::new(options.max_length * texts.len());
        let mut reference = Vec::new();
        for text in &texts {
            reference.extend(stream(
                &model.workers[0],
                text,
                lang,
                options.clone(),
                &cancel,
                &budget,
            )?);
        }
        // The last passage reuses a freed slot and must start with fresh state.
        for n in 1..=MAX_BATCH + 1 {
            let start = Instant::now();
            let frames = options.max_length * n;
            let pcm = batch.generate(
                &model.workers[0],
                &texts[..n],
                lang,
                &options,
                &cancel,
                frames,
            )?;
            eprintln!(
                "{n} passages: {:.2} ms/frame",
                start.elapsed().as_secs_f64() * 1000. / frames as f64
            );
            let expected = &reference[..frames * 1920];
            assert_eq!(pcm.len(), expected.len());
            let diff = pcm.iter().zip(expected).position(|(a, b)| a != b);
            assert_eq!(diff, None, "batch {n}: first PCM difference");
        }
        let err = batch
            .generate(&model.workers[0], &texts, lang, &options, &cancel, 3)
            .unwrap_err();
        assert_eq!(err.to_string(), "TTS frame limit reached");
        cancel.cancel();
        assert!(batch
            .render(&model.workers[0], &texts, lang, &options, &cancel)
            .is_err());
        Ok(())
    }
}
