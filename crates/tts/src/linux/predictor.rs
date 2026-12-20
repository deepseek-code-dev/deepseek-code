//! CPU decoding for the pinned 0.6B checkpoint. Both transformers
//! have the same layer shapes, but only the predictor shares a position.

mod native;

use super::projection::Projection;
use anyhow::{Context, Result};
use candle_core::{DType, Device, Layout, Storage, Tensor, D};
use candle_nn::{ops, VarBuilder};
use rayon::prelude::*;
use std::collections::HashMap;
use talechime_qwen3_tts::models::transformer::create_causal_mask;
use talechime_qwen3_tts::models::{
    AnyKVCache, CodePredictor, CodePredictorConfig, MRoPE, RoPEType, RotaryEmbedding, TalkerConfig,
};

type Weights = HashMap<String, Tensor>;
const PREFIX: &str = "talker.code_predictor";
const EPS: f32 = 1e-6;

// Both phases can have a single input position after sharing the voice prefix.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Phase {
    Prefill,
    Decode,
}

pub(super) struct TalkerDecoder {
    rope: RoPEType,
    layers: Vec<Layer>,
    norm: Tensor,
    head: Projection,
}

impl TalkerDecoder {
    pub(super) fn load(weights: &Weights) -> Result<Self> {
        let config = TalkerConfig::default();
        let rope = RoPEType::Multimodal(MRoPE::new(
            config.head_dim,
            config.rope_theta,
            config.mrope_section.context("expected MRoPE")?,
            &Device::Cpu,
        )?);
        let layers = (0..config.num_hidden_layers)
            .map(|i| Layer::load(weights, &format!("talker.model.layers.{i}")))
            .collect::<Result<_>>()?;
        Ok(Self {
            rope,
            layers,
            norm: weights
                .get("talker.model.norm.weight")
                .context("missing talker norm")?
                .to_dtype(DType::F32)?,
            head: projection(weights, "talker.codec_head")?,
        })
    }

    pub(super) fn step(
        &self,
        mut hidden: Tensor,
        states: &mut [(usize, &mut [AnyKVCache])],
        phase: Phase,
    ) -> Result<(Tensor, Tensor)> {
        for (layer_idx, layer) in self.layers.iter().enumerate() {
            hidden = layer.step(&hidden, phase, |q, k, v| {
                // Each passage may have started at a different time. Do not pad
                // the histories or allow attention across passage boundaries.
                let outputs = states
                    .par_iter_mut()
                    .enumerate()
                    .map(|(i, (pos, cache))| {
                        attention(
                            &q.narrow(0, i, 1)?,
                            &k.narrow(0, i, 1)?,
                            &v.narrow(0, i, 1)?,
                            &self.rope,
                            &mut cache[layer_idx],
                            *pos,
                        )
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(Tensor::cat(&outputs, 0)?)
            })?;
        }
        let hidden = ops::rms_norm(&hidden, &self.norm, EPS)?;
        // Even during prefill, the codec head sees only the last position.
        let logits = self.head.forward(&hidden)?;
        Ok((hidden, logits))
    }
}

pub(super) struct Predictor {
    native: Option<native::Decoder>,
    model: CodePredictor,
    prefill_mask: Option<Tensor>,
    rope: RoPEType,
    layers: Vec<Layer>,
    norm: Tensor,
    heads: Vec<Projection>,
}

impl Predictor {
    pub(super) fn load(weights: &Weights, checkpoint: &Weights) -> Result<Self> {
        let config = CodePredictorConfig::default();
        let rope = RoPEType::Standard(RotaryEmbedding::new(
            config.head_dim,
            17,
            config.rope_theta,
            &Device::Cpu,
        )?);
        let layers = (0..config.num_hidden_layers)
            .map(|i| Layer::load(checkpoint, &format!("{PREFIX}.model.layers.{i}")))
            .collect::<Result<_>>()?;
        let heads = (0..config.num_code_groups - 1)
            .map(|i| projection(checkpoint, &format!("{PREFIX}.lm_head.{i}")))
            .collect::<Result<_>>()?;
        let vb = VarBuilder::from_tensors(weights.clone(), DType::F32, &Device::Cpu).pp(PREFIX);
        let width = config.hidden_size;
        let norm = vb.get(width, "model.norm.weight")?;
        let mut predictor = Self {
            native: None,
            model: CodePredictor::new(config, vb)?,
            prefill_mask: None,
            rope,
            layers,
            norm,
            heads,
        };
        // The CPU GEMM reduction depth can vary with the detected caches.
        // Compare all five layers on a nonuniform input before opting in.
        let mask = create_causal_mask(2, 0, &Device::Cpu)?;
        let probe = Tensor::arange(0f32, (2 * width) as f32, &Device::Cpu)?
            .sin()?
            .reshape((1, 2, width))?;
        let model = &predictor.model;
        let reference = model.forward_prefill(&probe, &[], &mut model.new_kv_caches())?;
        let actual = predictor.prefill(&probe, &mask, &mut model.new_kv_caches())?;
        let bits = |t: Tensor| -> Result<_> {
            let values = t.flatten_all()?.to_vec1::<f32>()?;
            Ok(values.into_iter().map(f32::to_bits))
        };
        if bits(actual)?.eq(bits(reference)?) {
            predictor.native = native::Decoder::load(&predictor, weights)?;
            predictor.prefill_mask = Some(mask);
        }
        Ok(predictor)
    }

    pub(super) fn supports_batched_prefill(&self) -> bool {
        self.prefill_mask.is_some()
    }

    fn prefill(&self, input: &Tensor, mask: &Tensor, cache: &mut [AnyKVCache]) -> Result<Tensor> {
        self.prefill_with(input, mask, |i, k, v| {
            cache[i].update(k, v)?;
            Ok(())
        })
    }

    fn prefill_with(
        &self,
        input: &Tensor,
        mask: &Tensor,
        mut store: impl FnMut(usize, &Tensor, &Tensor) -> Result<()>,
    ) -> Result<Tensor> {
        let mut hidden = input.clone();
        for (i, layer) in self.layers.iter().enumerate() {
            hidden = layer.step(&hidden, Phase::Prefill, |q, k, v| {
                let (q, k) = self.rope.apply(q, k, 0)?;
                store(i, &k, v)?;
                prefill_attention(&q, &k, v, mask)
            })?;
        }
        Ok(ops::rms_norm(&hidden, &self.norm, EPS)?)
    }

    // Return all 15 codes per passage and the sum of the 16 embeddings.
    pub(super) fn frame(&self, input: &[Tensor]) -> Result<(Vec<Vec<u32>>, Tensor)> {
        if let (Some(decoder), Some(mask)) = (&self.native, &self.prefill_mask) {
            match input.len() {
                8 => return decoder.frame::<8>(self, input, mask),
                9 => return decoder.frame::<9>(self, input, mask),
                10 => return decoder.frame::<10>(self, input, mask),
                _ => (),
            }
        }
        self.tensor_frame(input)
    }

    fn tensor_frame(&self, input: &[Tensor]) -> Result<(Vec<Vec<u32>>, Tensor)> {
        let mut cache = self.model.new_kv_caches();
        let input = Tensor::cat(input, 0)?;
        let prefill = match &self.prefill_mask {
            Some(mask) => self.prefill(&input, mask, &mut cache)?,
            None => self.model.forward_prefill(&input, &[], &mut cache)?,
        };
        let mut hidden = prefill.narrow(1, 1, 1)?;
        let mut embeddings = vec![input.narrow(1, 1, 1)?];
        let mut codes = Vec::with_capacity(self.heads.len());
        for (group, head) in self.heads.iter().enumerate() {
            if group > 0 {
                for (layer, kv) in self.layers.iter().zip(&mut cache) {
                    hidden = layer.step(&hidden, Phase::Decode, |q, k, v| {
                        attention(q, k, v, &self.rope, kv, group + 1)
                    })?;
                }
                hidden = ops::rms_norm(&hidden, &self.norm, EPS)?;
            }
            let ids = head.forward(&hidden)?.argmax(D::Minus1)?.flatten_all()?;
            hidden = self
                .model
                .embed_codes_for_group(group, &ids)?
                .transpose(0, 1)?;
            embeddings.push(hidden.clone());
            codes.push(ids);
        }
        let codes = Tensor::stack(&codes, 1)?.to_vec2()?;
        let summed = Tensor::stack(&embeddings, 0)?.sum(0)?;
        Ok((codes, summed))
    }
}

fn projection(weights: &Weights, prefix: &str) -> Result<Projection> {
    let name = format!("{prefix}.weight");
    Projection::new(
        weights
            .get(&name)
            .with_context(|| format!("missing {name}"))?,
    )
}

struct Layer {
    q: Projection,
    k: Projection,
    v: Projection,
    o: Projection,
    gate: Projection,
    up: Projection,
    down: Projection,
    input_norm: Tensor,
    q_norm: Tensor,
    k_norm: Tensor,
    post_norm: Tensor,
}

impl Layer {
    fn load(weights: &Weights, prefix: &str) -> Result<Self> {
        let proj = |key: &str| projection(weights, &format!("{prefix}.{key}_proj"));
        let norm = |key: &str| -> Result<Tensor> {
            let name = format!("{prefix}.{key}.weight");
            Ok(weights
                .get(&name)
                .with_context(|| format!("missing {name}"))?
                .to_dtype(DType::F32)?)
        };
        Ok(Self {
            q: proj("self_attn.q")?,
            k: proj("self_attn.k")?,
            v: proj("self_attn.v")?,
            o: proj("self_attn.o")?,
            gate: proj("mlp.gate")?,
            up: proj("mlp.up")?,
            down: proj("mlp.down")?,
            input_norm: norm("input_layernorm")?,
            q_norm: norm("self_attn.q_norm")?,
            k_norm: norm("self_attn.k_norm")?,
            post_norm: norm("post_attention_layernorm")?,
        })
    }

    fn step(
        &self,
        x: &Tensor,
        phase: Phase,
        attend: impl FnOnce(&Tensor, &Tensor, &Tensor) -> Result<Tensor>,
    ) -> Result<Tensor> {
        let (batch, seq, _) = x.dims3()?;
        let project = match phase {
            Phase::Prefill => Projection::prefill,
            Phase::Decode => Projection::forward,
        };
        let input = ops::rms_norm(x, &self.input_norm, EPS)?;
        // Let workers finishing one projection take rows from the others.
        let (q, (k, v)) = rayon::join(
            || project(&self.q, &input),
            || rayon::join(|| project(&self.k, &input), || project(&self.v, &input)),
        );
        let q = ops::rms_norm(&q?.reshape((batch, seq, 16, 128))?, &self.q_norm, EPS)?;
        let k = ops::rms_norm(&k?.reshape((batch, seq, 8, 128))?, &self.k_norm, EPS)?;
        let v = v?.reshape((batch, seq, 8, 128))?;
        let attn = attend(
            &q.transpose(1, 2)?,
            &k.transpose(1, 2)?,
            &v.transpose(1, 2)?,
        )?;
        let residual = (x + project(&self.o, &attn.reshape((batch, seq, ()))?)?)?;
        let h = ops::rms_norm(&residual, &self.post_norm, EPS)?;
        if phase == Phase::Decode && batch >= 8 {
            return Ok(residual.add(&self.down.gated(&h, &self.gate, &self.up)?)?);
        }
        let (gate, up) = rayon::join(
            || -> Result<_> { Ok(ops::silu(&project(&self.gate, &h)?)?) },
            || project(&self.up, &h),
        );
        let gated = (gate? * up?)?;
        Ok(residual.add(&project(&self.down, &gated)?)?)
    }
}

// The two positions share a passage, not a timestamp. Preserve the causal
// mask and Candle's small-matrix reduction for this first attention step.
fn prefill_attention(q: &Tensor, k: &Tensor, v: &Tensor, mask: &Tensor) -> Result<Tensor> {
    let batch = q.dim(0)?;
    let repeat = |t: &Tensor| {
        t.unsqueeze(2)?
            .expand((batch, 8, 2, 2, 128))?
            .reshape((batch, 16, 2, 128))
    };
    let kt = repeat(k)?.transpose(2, 3)?.contiguous()?;
    let scores = (q.contiguous()?.matmul(&kt)? * (1.0 / 128f64.sqrt()))?;
    Ok(ops::softmax_last_dim(&scores.broadcast_add(mask)?)?
        .matmul(&repeat(v)?.contiguous()?)?
        .transpose(1, 2)?)
}

fn attention(
    q: &Tensor,
    k: &Tensor,
    v: &Tensor,
    rope: &RoPEType,
    kv: &mut AnyKVCache,
    pos: usize,
) -> Result<Tensor> {
    let (q, k) = rope.apply(q, k, pos)?;
    let (k, v) = kv.update(&k, v)?;
    grouped_attention(&q, &k, &v)
}

fn grouped_attention(q: &Tensor, k: &Tensor, v: &Tensor) -> Result<Tensor> {
    // Keep a small, bounded score buffer per worker. Very short products
    // use a different reduction in gemm; leave those and long tails to Candle.
    let (batch, heads, len, width) = k.dims4()?;
    if !(3..=MAX_HISTORY).contains(&len)
        || (heads, width) != (8, 128)
        || v.dims() != k.dims()
        || q.dims() != [batch, 16, 1, 128]
        || !q.is_contiguous()
        || k.stride()[3] != 1
        || v.stride()[3] != 1
        || !super::projection::supported()
    {
        return candle_attention(q, k, v);
    }

    let (qs, ql) = q.storage_and_layout();
    let (ks, kl) = k.storage_and_layout();
    let (vs, vl) = v.storage_and_layout();
    let q = &floats(&qs)?[ql.start_offset()..];
    let k = floats(&ks)?;
    let v = floats(&vs)?;
    let mut output = vec![0.; batch * 16 * 128];
    output.par_chunks_mut(256).enumerate().for_each(|(i, dst)| {
        let keys = History::head(k, kl, i);
        let values = History::head(v, vl, i);
        let queries = &q[i * 256..][..256];
        // SAFETY: the fast path requires AVX2 and FMA.
        unsafe { attend_pair(queries, keys, values, len, dst) };
    });
    Ok(Tensor::from_vec(output, (batch, 16, 1, 128), &Device::Cpu)?)
}

fn floats(storage: &Storage) -> Result<&[f32]> {
    let Storage::Cpu(cpu) = storage else {
        anyhow::bail!("expected CPU attention inputs");
    };
    Ok(cpu.as_slice()?)
}

// Concat caches can be time-major; preallocated caches and narrowed views
// can also have padding or a nonzero offset. Only the last axis is packed.
struct History<'a> {
    data: &'a [f32],
    stride: usize,
}

impl<'a> History<'a> {
    fn head(data: &'a [f32], layout: &Layout, i: usize) -> Self {
        let strides = layout.stride();
        let start = layout.start_offset() + i / 8 * strides[0] + i % 8 * strides[1];
        Self {
            data: &data[start..],
            stride: strides[2],
        }
    }

    fn at(&self, t: usize) -> &[f32] {
        &self.data[t * self.stride..][..128]
    }
}

const MAX_HISTORY: usize = 256;

// Share each key and value between its two queries. Match the contiguous
// Candle GEMMs: accumulate scores in channel order and values in time order.
#[target_feature(enable = "avx2,fma")]
fn attend_pair(q: &[f32], keys: History, values: History, len: usize, dst: &mut [f32]) {
    use candle_core::cpu::kernels::VecOps;

    let mut scores = [[0.; MAX_HISTORY]; 2];
    let scale = (1. / 128f64.sqrt()) as f32;
    for t in 0..len {
        let k = keys.at(t);
        let (mut a, mut b) = (0., 0.);
        for j in 0..128 {
            a = k[j].mul_add(q[j], a);
            b = k[j].mul_add(q[128 + j], b);
        }
        scores[0][t] = a * scale;
        scores[1][t] = b * scale;
    }
    for row in &mut scores {
        let row = &mut row[..len];
        let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        for x in row.iter_mut() {
            *x = (*x - max).exp();
        }
        let mut sum = 0.;
        // SAFETY: use Candle's softmax reduction on exactly the live slice.
        unsafe { f32::vec_reduce_sum(row.as_ptr(), &mut sum, row.len()) };
        for x in row {
            *x /= sum;
        }
    }
    let mut output = [[0.; 128]; 2];
    for t in 0..len {
        let v = values.at(t);
        for j in 0..128 {
            for h in 0..2 {
                output[h][j] = scores[h][t].mul_add(v[j], output[h][j]);
            }
        }
    }
    dst.copy_from_slice(output.as_flattened());
}

fn candle_attention(q: &Tensor, k: &Tensor, v: &Tensor) -> Result<Tensor> {
    let batch = q.dim(0)?;
    let q = q.reshape((batch, 8, 2, 128))?;
    // A strided transpose changes the GEMM reduction order for short histories.
    let kt = k.transpose(2, 3)?.contiguous()?;
    let scores = (q.matmul(&kt)? * (1.0 / 128f64.sqrt()))?;
    // Concatenating along time can swap the batch and head strides. Candle's
    // CPU matmul needs a single stride across both dimensions.
    Ok(ops::softmax_last_dim(&scores)?
        .matmul(&v.contiguous()?)?
        .reshape((batch, 16, 1, 128))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefill_masks_future_positions_and_keeps_head_pairs_separate() -> Result<()> {
        let cpu = &Device::Cpu;
        let q = Tensor::zeros((2, 16, 2, 128), DType::F32, cpu)?;
        let k = Tensor::zeros((2, 8, 2, 128), DType::F32, cpu)?;
        let v = Tensor::arange(0f32, 32., cpu)?
            .reshape((2, 8, 2, 1))?
            .expand((2, 8, 2, 128))?;
        let out = prefill_attention(&q, &k, &v, &create_causal_mask(2, 0, cpu)?)?;
        assert_eq!(out.dims(), &[2, 2, 16, 128]);
        let out = out.narrow(3, 0, 1)?.squeeze(3)?.to_vec3::<f32>()?;
        for (i, passage) in out.iter().enumerate() {
            for h in 0..16 {
                let first = (i * 16 + h / 2 * 2) as f32;
                assert_eq!(passage[0][h], first);
                assert_eq!(passage[1][h], first + 0.5);
            }
        }
        Ok(())
    }

    #[test]
    fn attention_respects_offsets_and_time_major_keys() -> Result<()> {
        let cpu = &Device::Cpu;
        let batch = 3;
        let q = Tensor::randn(0f32, 1., (batch + 1, 16, 1, 128), cpu)?.narrow(0, 1, batch)?;
        for len in (2..=16).chain([MAX_HISTORY, MAX_HISTORY + 1]) {
            let k = Tensor::randn(0f32, 1., (len + 1, 8, batch, 128), cpu)?
                .narrow(0, 1, len)?
                .transpose(0, 2)?;
            let v = Tensor::randn(0f32, 1., (batch, 8, len + 3, 128), cpu)?.narrow(2, 2, len)?;
            let actual = grouped_attention(&q, &k, &v)?
                .flatten_all()?
                .to_vec1::<f32>()?;
            let expected = candle_attention(&q, &k, &v)?
                .flatten_all()?
                .to_vec1::<f32>()?;
            assert!(
                actual
                    .iter()
                    .map(|x| x.to_bits())
                    .eq(expected.iter().map(|x| x.to_bits())),
                "history length {len}"
            );
        }
        Ok(())
    }

    #[test]
    fn paired_queries_match_repeated_kv_heads() -> Result<()> {
        for (batch, len) in [
            (8, 3),
            (8, 16),
            (9, 3),
            (10, 3),
            (10, 16),
            (1, 31),
            (1, 128),
            (1, 129),
            (1, 257),
        ] {
            let rand = |heads, n| Tensor::randn(0f32, 1., (batch, heads, n, 128), &Device::Cpu);
            let (q, k) = (rand(16, 1)?, rand(8, len)?);
            // The predictor's concatenated values can be stored time-major.
            let v = Tensor::randn(0f32, 1., (len, 8, batch, 128), &Device::Cpu)?.transpose(0, 2)?;
            let repeat = |t: &Tensor| {
                t.unsqueeze(2)?
                    .expand((batch, 8, 2, len, 128))?
                    .reshape((batch, 16, len, 128))
            };
            let kt = repeat(&k)?.transpose(2, 3)?.contiguous()?;
            let scores = (q.matmul(&kt)? * (1.0 / 128f64.sqrt()))?;
            let expected = ops::softmax_last_dim(&scores)?.matmul(&repeat(&v)?)?;
            let actual = grouped_attention(&q, &k, &v)?;
            assert_eq!(actual.dims(), expected.dims());
            let actual = actual.flatten_all()?.to_vec1::<f32>()?;
            let expected = expected.flatten_all()?.to_vec1::<f32>()?;
            assert_eq!(actual, expected, "batch {batch}, length {len}");
        }
        Ok(())
    }
}
