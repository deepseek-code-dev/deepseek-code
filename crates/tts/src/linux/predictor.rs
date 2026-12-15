//! Single-token decoding for the pinned 0.6B checkpoint. Both transformers
//! have the same layer shapes, but only the predictor shares a position.

use super::projection::Projection;
use anyhow::{Context, Result};
use candle_core::{DType, Device, Tensor, D};
use candle_nn::{ops, VarBuilder};
use rayon::prelude::*;
use std::collections::HashMap;
use talechime_qwen3_tts::models::{
    AnyKVCache, CodePredictor, CodePredictorConfig, MRoPE, RoPEType, RotaryEmbedding, TalkerConfig,
};

type Weights = HashMap<String, Tensor>;
const PREFIX: &str = "talker.code_predictor";
const EPS: f32 = 1e-6;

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
    ) -> Result<(Tensor, Tensor)> {
        for (layer_idx, layer) in self.layers.iter().enumerate() {
            hidden = layer.step(&hidden, |q, k, v| {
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
        let logits = self.head.forward(&hidden)?;
        Ok((hidden, logits))
    }
}

pub(super) struct Predictor {
    model: CodePredictor,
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
        let norm = vb.get(config.hidden_size, "model.norm.weight")?;
        Ok(Self {
            model: CodePredictor::new(config, vb)?,
            rope,
            layers,
            norm,
            heads,
        })
    }

    // Return all 15 codes per passage and the sum of the 16 embeddings.
    pub(super) fn frame(&self, input: &[Tensor]) -> Result<(Vec<Vec<u32>>, Tensor)> {
        let mut cache = self.model.new_kv_caches();
        let input = Tensor::cat(input, 0)?;
        let prefill = self.model.forward_prefill(&input, &[], &mut cache)?;
        let mut hidden = prefill.narrow(1, 1, 1)?;
        let mut embeddings = vec![input.narrow(1, 1, 1)?];
        let mut codes = Vec::with_capacity(self.heads.len());
        for (group, head) in self.heads.iter().enumerate() {
            if group > 0 {
                for (layer, kv) in self.layers.iter().zip(&mut cache) {
                    hidden = layer.step(&hidden, |q, k, v| {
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

    // Single token only: all cached keys are causal.
    fn step(
        &self,
        x: &Tensor,
        attend: impl FnOnce(&Tensor, &Tensor, &Tensor) -> Result<Tensor>,
    ) -> Result<Tensor> {
        let batch = x.dim(0)?;
        let input = ops::rms_norm(x, &self.input_norm, EPS)?;
        let q = self.q.forward(&input)?.reshape((batch, 16, 1, 128))?;
        let k = self.k.forward(&input)?.reshape((batch, 8, 1, 128))?;
        let v = self.v.forward(&input)?.reshape((batch, 8, 1, 128))?;
        let q = ops::rms_norm(&q, &self.q_norm, EPS)?;
        let k = ops::rms_norm(&k, &self.k_norm, EPS)?;
        let attn = attend(&q, &k, &v)?;
        let residual = (x + self.o.forward(&attn.reshape((batch, 1, ()))?)?)?;
        let h = ops::rms_norm(&residual, &self.post_norm, EPS)?;
        let gated = (ops::silu(&self.gate.forward(&h)?)? * self.up.forward(&h)?)?;
        Ok(residual.add(&self.down.forward(&gated)?)?)
    }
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
    // Each pair of queries attends to the same key/value head. Use two
    // query rows per head instead of duplicating the growing history.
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
