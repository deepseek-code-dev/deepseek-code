//! Single-token code-predictor decode. The two-token prefill and the final
//! embedding reduction stay on the reference path, with their own rounding.
use super::{floats, Layer, Predictor, Weights, EPS, PREFIX};
use anyhow::{ensure, Result};
use candle_core::{cpu::kernels::VecOps, Device, Tensor};
use rayon::prelude::*;

const WIDTH: usize = 1024;
const HEADS: usize = 8;
const GROUPS: usize = 15;
const POSITIONS: usize = GROUPS + 1;
const VOCAB: usize = 2048;

struct Norms {
    input: Vec<f32>,
    query: Vec<f32>,
    key: Vec<f32>,
    post: Vec<f32>,
}

pub(super) struct Decoder {
    rotation: Vec<f32>,
    layers: Vec<Norms>,
    norm: Vec<f32>,
    embeddings: Vec<Tensor>,
}

// One per passage and KV head, private to one frame. Across time the 16
// scores vectorize without changing a single dot product's reduction order.
#[derive(Clone)]
struct Head {
    keys: [[f32; POSITIONS]; 128],
    values: [[f32; 128]; POSITIONS],
}

impl Decoder {
    pub(super) fn load(model: &Predictor, weights: &Weights) -> Result<Option<Self>> {
        if !is_x86_feature_detected!("avx512f")
            || model.heads.len() != GROUPS
            || model.norm.dims() != [WIDTH]
        {
            return Ok(None);
        }
        // Recover the exact model frequencies once by rotating (1, 0).
        let basis = Tensor::from_vec(
            (0..POSITIONS * 128)
                .map(|i| if i % 128 < 64 { 1f32 } else { 0. })
                .collect(),
            (1, 1, POSITIONS, 128),
            &Device::Cpu,
        )?;
        let rotation = model
            .rope
            .apply(&basis, &basis, 0)?
            .0
            .flatten_all()?
            .to_vec1()?;
        let mut layers = Vec::new();
        for layer in &model.layers {
            if layer.input_norm.dims() != [WIDTH]
                || layer.post_norm.dims() != [WIDTH]
                || layer.q_norm.dims() != [128]
                || layer.k_norm.dims() != [128]
            {
                return Ok(None);
            }
            layers.push(Norms {
                input: layer.input_norm.to_vec1()?,
                query: layer.q_norm.to_vec1()?,
                key: layer.k_norm.to_vec1()?,
                post: layer.post_norm.to_vec1()?,
            });
        }
        let mut embeddings = Vec::new();
        for i in 0..GROUPS {
            let Some(table) = weights.get(&format!("{PREFIX}.model.codec_embedding.{i}.weight"))
            else {
                return Ok(None);
            };
            if table.dims() != [VOCAB, WIDTH]
                || !table.is_contiguous()
                || table.dtype() != candle_core::DType::F32
            {
                return Ok(None);
            }
            embeddings.push(table.clone());
        }
        Ok(Some(Self {
            rotation,
            layers,
            norm: model.norm.to_vec1()?,
            embeddings,
        }))
    }

    pub(super) fn frame<const N: usize>(
        &self,
        model: &Predictor,
        input: &[Tensor],
        mask: &Tensor,
    ) -> Result<(Vec<Vec<u32>>, Tensor)> {
        let mut cache = Vec::new();
        if cache
            .try_reserve_exact(N * HEADS * self.layers.len())
            .is_err()
        {
            return model.tensor_frame(input);
        }
        let input = Tensor::cat(input, 0)?;
        ensure!(input.dims() == [N, 2, WIDTH], "unexpected predictor input");
        cache.resize(
            N * HEADS * self.layers.len(),
            Head {
                keys: [[0.; POSITIONS]; 128],
                values: [[0.; 128]; POSITIONS],
            },
        );
        let hidden = model.prefill_with(&input, mask, |i, k, v| {
            let state = &mut cache[i * N * HEADS..][..N * HEADS];
            seed(state, k, v)
        })?;
        let mut hidden = hidden.narrow(1, 1, 1)?.flatten_all()?.to_vec1::<f32>()?;
        let mut embeddings = input.narrow(1, 1, 1)?.flatten_all()?.to_vec1::<f32>()?;
        embeddings.reserve(GROUPS * N * WIDTH);
        let mut codes = vec![Vec::with_capacity(GROUPS); N];
        for (group, head) in model.heads.iter().enumerate() {
            if group > 0 {
                let pos = group + 1;
                let rotation = &self.rotation[pos * 128..][..128];
                for ((layer, norms), state) in model
                    .layers
                    .iter()
                    .zip(&self.layers)
                    .zip(cache.chunks_exact_mut(N * HEADS))
                {
                    norms.step::<N>(layer, &mut hidden, state, rotation, pos)?;
                }
                normalize(&mut hidden, &self.norm);
            }
            let logits = head.decode::<N>(&hidden)?;
            ensure!(logits.len() == N * VOCAB, "unexpected predictor vocabulary");
            let (storage, layout) = self.embeddings[group].storage_and_layout();
            let table = &floats(&storage)?[layout.start_offset()..];
            for ((row, ids), dst) in logits
                .chunks_exact(VOCAB)
                .zip(&mut codes)
                .zip(hidden.chunks_exact_mut(WIDTH))
            {
                // Like Candle's argmax, keep the first maximum in a tie.
                let mut best = 0;
                for i in 1..row.len() {
                    if row[i] > row[best] {
                        best = i;
                    }
                }
                ids.push(best as u32);
                dst.copy_from_slice(&table[best * WIDTH..][..WIDTH]);
            }
            embeddings.extend_from_slice(&hidden);
        }
        let summed =
            Tensor::from_vec(embeddings, (GROUPS + 1, N, 1, WIDTH), &Device::Cpu)?.sum(0)?;
        Ok((codes, summed))
    }
}

fn seed(state: &mut [Head], k: &Tensor, v: &Tensor) -> Result<()> {
    let shape = [state.len() / HEADS, HEADS, 2, 128];
    ensure!(
        k.dims() == shape && v.dims() == shape,
        "unexpected predictor prefill layout"
    );
    let (ks, kl) = k.storage_and_layout();
    let (vs, vl) = v.storage_and_layout();
    ensure!(
        kl.stride()[3] == 1 && vl.stride()[3] == 1,
        "strided prefill channels"
    );
    let keys = floats(&ks)?;
    let values = floats(&vs)?;
    for (i, head) in state.iter_mut().enumerate() {
        let k = super::History::head(keys, kl, i);
        let v = super::History::head(values, vl, i);
        for t in 0..2 {
            for (dst, &src) in head.keys.iter_mut().zip(k.at(t)) {
                dst[t] = src;
            }
            head.values[t].copy_from_slice(v.at(t));
        }
    }
    Ok(())
}

fn normalize(values: &mut [f32], weights: &[f32]) {
    for row in values.chunks_exact_mut(weights.len()) {
        let rms = (row.iter().map(|x| x * x).sum::<f32>() / row.len() as f32 + EPS).sqrt();
        for (v, w) in row.iter_mut().zip(weights) {
            *v = *v / rms * w;
        }
    }
}

fn rotate(values: &mut [f32], table: &[f32]) {
    for row in values.chunks_exact_mut(128) {
        for i in 0..64 {
            let (x, y) = (row[i], row[i + 64]);
            let (c, s) = (table[i], table[i + 64]);
            row[i] = x * c - y * s;
            row[i + 64] = y * c + x * s;
        }
    }
}

impl Norms {
    fn step<const N: usize>(
        &self,
        layer: &Layer,
        x: &mut [f32],
        state: &mut [Head],
        rotation: &[f32],
        pos: usize,
    ) -> Result<()> {
        let mut h = x.to_vec();
        normalize(&mut h, &self.input);
        let (q, (k, v)) = rayon::join(
            || layer.q.decode::<N>(&h),
            || rayon::join(|| layer.k.decode::<N>(&h), || layer.v.decode::<N>(&h)),
        );
        let (mut q, mut k, v) = (q?, k?, v?);
        ensure!(
            q.len() == 2 * N * WIDTH && k.len() == N * WIDTH && v.len() == N * WIDTH,
            "unexpected QKV shape"
        );
        state
            .par_iter_mut()
            .zip(q.par_chunks_exact_mut(256))
            .zip(k.par_chunks_exact_mut(128))
            .zip(v.par_chunks_exact(128))
            .for_each(|(((head, q), k), v)| {
                normalize(q, &self.query);
                normalize(k, &self.key);
                rotate(q, rotation);
                rotate(k, rotation);
                // SAFETY: Decoder is constructed only on AVX-512F CPUs.
                unsafe { head.attend(q, k, v, pos) };
            });
        let out = layer.o.decode::<N>(&q)?;
        ensure!(out.len() == x.len(), "unexpected output projection");
        for (a, b) in x.iter_mut().zip(out) {
            *a += b;
        }
        h.copy_from_slice(x);
        normalize(&mut h, &self.post);
        let delta = layer.down.gated_rows::<N>(&h, &layer.gate, &layer.up)?;
        ensure!(delta.len() == x.len(), "unexpected FFN output");
        for (a, b) in x.iter_mut().zip(delta) {
            *a += b;
        }
        Ok(())
    }
}

impl Head {
    #[target_feature(enable = "avx512f")]
    fn attend(&mut self, q: &mut [f32], k: &[f32], v: &[f32], pos: usize) {
        self.values[pos].copy_from_slice(v);
        let mut scores = [[0f32; POSITIONS]; 2];
        for j in 0..128 {
            self.keys[j][pos] = k[j];
            for t in 0..POSITIONS {
                let key = self.keys[j][t];
                scores[0][t] = key.mul_add(q[j], scores[0][t]);
                scores[1][t] = key.mul_add(q[128 + j], scores[1][t]);
            }
        }
        let scale = (1. / 128f64.sqrt()) as f32;
        for row in &mut scores {
            let row = &mut row[..=pos];
            for val in row.iter_mut() {
                *val *= scale;
            }
            let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            for val in row.iter_mut() {
                *val = (*val - max).exp();
            }
            let mut sum = 0.;
            // SAFETY: exactly the initialized prefix, with a valid sum destination.
            unsafe { f32::vec_reduce_sum(row.as_ptr(), &mut sum, row.len()) };
            for val in row {
                *val /= sum;
            }
        }
        let mut output = [[0.; 128]; 2];
        for (t, v) in self.values[..=pos].iter().enumerate() {
            for j in 0..128 {
                for h in 0..2 {
                    output[h][j] = scores[h][t].mul_add(v[j], output[h][j]);
                }
            }
        }
        q.copy_from_slice(output.as_flattened());
    }
}

#[cfg(test)]
mod tests {
    use super::super::{attend_pair, attention, History, Phase};
    use super::*;
    use candle_core::{safetensors, DType};
    use std::path::Path;

    #[test]
    fn transposed_keys_preserve_each_attention_prefix() -> Result<()> {
        if !is_x86_feature_detected!("avx512f") || !crate::linux::projection::supported() {
            return Ok(());
        }
        let cpu = &Device::Cpu;
        let k = Tensor::arange(0f32, (3 * HEADS * 2 * 128) as f32, cpu)?
            .sin()?
            .reshape((3, HEADS, 2, 128))?
            .narrow(0, 1, 2)?
            .transpose(0, 2)?;
        let v = Tensor::arange(0f32, (2 * HEADS * 3 * 128) as f32, cpu)?
            .cos()?
            .reshape((2, HEADS, 3, 128))?
            .narrow(2, 1, 2)?;
        // Poison unused slots: they must not contribute to the softmax or output.
        let mut state = vec![
            Head {
                keys: [[f32::NAN; POSITIONS]; 128],
                values: [[f32::NAN; 128]; POSITIONS],
            };
            2 * HEADS
        ];
        assert!(seed(&mut state, &k.narrow(2, 0, 1)?, &v).is_err());
        seed(&mut state, &k, &v)?;
        for (i, head) in state.iter_mut().enumerate() {
            let data = |x: &Tensor| -> Result<_> {
                let mut values = x
                    .get(i / HEADS)?
                    .get(i % HEADS)?
                    .flatten_all()?
                    .to_vec1::<f32>()?;
                values.resize(POSITIONS * 128, 0.);
                Ok(values)
            };
            let (mut keys, mut values) = (data(&k)?, data(&v)?);
            for pos in 2..POSITIONS {
                let mut q: [f32; 256] =
                    std::array::from_fn(|j| ((i + pos + j) as f32 * 0.13).sin());
                let mut expected = [0.; 256];
                let j = pos * 128;
                keys[j..j + 128].copy_from_slice(&q[..128]);
                values[j..j + 128].copy_from_slice(&q[128..]);
                // SAFETY: both kernels' required CPU features were checked above.
                unsafe {
                    attend_pair(
                        &q,
                        History {
                            data: &keys,
                            stride: 128,
                        },
                        History {
                            data: &values,
                            stride: 128,
                        },
                        pos + 1,
                        &mut expected,
                    );
                    head.attend(&mut q, &keys[j..j + 128], &values[j..j + 128], pos);
                }
                assert_eq!(
                    q.map(f32::to_bits),
                    expected.map(f32::to_bits),
                    "head {i}, pos {pos}"
                );
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires 0.6B weights and AVX-512F"]
    fn predictor_layers_codes_and_embedding_bits() -> Result<()> {
        ensure!(is_x86_feature_detected!("avx512f") && crate::linux::projection::supported());
        let path = std::env::var("TTS_TEST_MODEL")?;
        let mut checkpoint =
            safetensors::load(Path::new(&path).join("model.safetensors"), &Device::Cpu)?;
        checkpoint.retain(|key, _| key.starts_with(PREFIX));
        let mut weights = checkpoint.clone();
        for t in weights.values_mut() {
            *t = t.to_dtype(DType::F32)?;
        }
        let model = Predictor::load(&weights, &checkpoint)?;
        let decoder = model.native.as_ref().expect("native predictor not enabled");
        let input = Tensor::arange(0f32, (11 * 2 * WIDTH) as f32, &Device::Cpu)?
            .sin()?
            .reshape((11, 2, WIDTH))?;
        let passages = (1..=10)
            .map(|i| input.narrow(0, i, 1))
            .collect::<candle_core::Result<Vec<_>>>()?;
        let bits = |t: &Tensor| -> Result<_> {
            Ok(t.flatten_all()?
                .to_vec1::<f32>()?
                .into_iter()
                .map(f32::to_bits))
        };
        for n in [10, 8, 9, 10] {
            let (ids, sum) = model.frame(&passages[..n])?;
            let (expected, reference) = model.tensor_frame(&passages[..n])?;
            assert_eq!(ids, expected, "batch {n}");
            assert_eq!(sum.dims(), &[n, 1, WIDTH]);
            assert!(bits(&sum)?.eq(bits(&reference)?), "batch {n}");
        }

        // The winning code alone can hide a rounding change inside a layer.
        const N: usize = 10;
        let mut cache = model.model.new_kv_caches();
        let mut states = vec![
            Head {
                keys: [[0.; POSITIONS]; 128],
                values: [[0.; 128]; POSITIONS]
            };
            N * HEADS * model.layers.len()
        ];
        let mask = model.prefill_mask.as_ref().unwrap();
        let prefill = model.prefill_with(&Tensor::cat(&passages, 0)?, mask, |i, k, v| {
            cache[i].update(k, v)?;
            seed(&mut states[i * N * HEADS..][..N * HEADS], k, v)
        })?;
        // RMSNorm needs a packed row per passage, like an embedding lookup.
        let mut reference = prefill.narrow(1, 1, 1)?.contiguous()?;
        let mut x = reference.flatten_all()?.to_vec1::<f32>()?;
        for pos in 2..POSITIONS {
            let rotation = &decoder.rotation[pos * 128..][..128];
            for (i, layer) in model.layers.iter().enumerate() {
                reference = layer.step(&reference, Phase::Decode, |q, k, v| {
                    attention(q, k, v, &model.rope, &mut cache[i], pos)
                })?;
                let state = &mut states[i * N * HEADS..][..N * HEADS];
                decoder.layers[i].step::<N>(layer, &mut x, state, rotation, pos)?;
                assert!(
                    bits(&reference)?.eq(x.iter().copied().map(f32::to_bits)),
                    "layer {i}, position {pos}"
                );
            }
        }
        Ok(())
    }
}
