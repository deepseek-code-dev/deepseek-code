//! CPU decoder for the pinned 12 Hz checkpoint. Keep the large vocoder maps
//! time-major: Candle's CPU conv1d otherwise transposes back to channel-major
//! after each GEMM, only to unfold the same samples again for the next layer.

use anyhow::{ensure, Context, Result};
use candle_core::{CpuStorage, DType, Device, Storage, Tensor, D};
use rayon::prelude::*;
use std::collections::HashMap;
use talechime_qwen3_tts::models::codec::{
    decoder_12hz::UpsampleStage, CausalConv1d, Decoder12HzConfig,
};
use tokio_util::sync::CancellationToken;

pub(super) struct Waveform {
    config: Decoder12HzConfig,
    weights: HashMap<String, Tensor>,
    books: Vec<Tensor>,
    pre: CausalConv1d,
    stages: Vec<UpsampleStage>,
    initial: CausalConv1d,
}

impl Waveform {
    pub(super) fn load(weights: &HashMap<String, Tensor>) -> Result<Self> {
        let config = Decoder12HzConfig::default();
        let get = |key: &str| {
            weights
                .get(key)
                .cloned()
                .with_context(|| format!("missing decoder weight {key}"))
        };
        let mut books = Vec::new();
        for i in 0..config.num_quantizers {
            let (group, layer) = if i == 0 {
                ("first", 0)
            } else {
                ("rest", i - 1)
            };
            let key = format!("decoder.quantizer.rvq_{group}.vq.layers.{layer}._codebook");
            let usage = get(&format!("{key}.cluster_usage"))?.clamp(1e-7f32, f32::MAX)?;
            books.push(get(&format!("{key}.embedding_sum"))?.broadcast_div(&usage.unsqueeze(1)?)?);
        }
        let conv = |name: &str| {
            CausalConv1d::from_weights(
                get(&format!("{name}.conv.weight"))?,
                Some(get(&format!("{name}.conv.bias"))?),
                1,
            )
        };
        let mut stages = Vec::new();
        for (i, &ratio) in config.upsampling_ratios.iter().enumerate() {
            let w = |key: &str| get(&format!("decoder.upsample.{i}.{key}"));
            stages.push(UpsampleStage::from_weights(
                w("0.conv.weight")?,
                w("0.conv.bias")?,
                w("1.dwconv.conv.weight")?,
                w("1.dwconv.conv.bias")?,
                w("1.norm.weight")?,
                w("1.norm.bias")?,
                w("1.pwconv1.weight")?,
                w("1.pwconv1.bias")?,
                w("1.pwconv2.weight")?,
                w("1.pwconv2.bias")?,
                w("1.gamma")?,
                ratio,
            )?);
        }
        Ok(Self {
            config,
            weights: weights
                .iter()
                .filter(|(k, _)| {
                    k.starts_with("decoder.pre_transformer.")
                        || k.starts_with("decoder.decoder.")
                        || k.ends_with(".output_proj.weight")
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            books,
            pre: conv("decoder.pre_conv")?,
            stages,
            initial: conv("decoder.decoder.0")?,
        })
    }

    fn weight(&self, key: &str) -> Result<&Tensor> {
        self.weights
            .get(key)
            .with_context(|| format!("missing decoder weight {key}"))
    }

    fn quantize(&self, frames: &[Vec<u32>]) -> Result<Tensor> {
        let n = frames.len();
        ensure!(
            n > 0 && frames.iter().all(|row| row.len() == self.books.len()),
            "invalid codec frame"
        );
        let lookup = |i: usize| -> Result<Tensor> {
            let ids = frames
                .iter()
                .map(|row| {
                    if i == 0 {
                        row[i] % self.config.codebook_size as u32
                    } else {
                        row[i]
                    }
                })
                .collect::<Vec<_>>();
            Ok(self.books[i].index_select(&Tensor::from_vec(ids, n, &Device::Cpu)?, 0)?)
        };
        let project = |x: Tensor, name: &str| -> Result<Tensor> {
            let w = self.weight(&format!("decoder.quantizer.rvq_{name}.output_proj.weight"))?;
            Ok(x.matmul(&w.squeeze(2)?.t()?)?)
        };
        let mut rest = lookup(1)?;
        for i in 2..self.books.len() {
            rest = rest.add(&lookup(i)?)?;
        }
        let codes = project(lookup(0)?, "first")?.add(&project(rest, "rest")?)?;
        let hidden = self.pre.forward(&codes.unsqueeze(0)?.transpose(1, 2)?)?;
        Ok(hidden.squeeze(0)?.t()?)
    }

    // TaleChime exposes only the final clamped waveform, not the input to the
    // vocoder. Match its full-window 12 Hz feature transform in F32.
    fn features(&self, frames: &[Vec<u32>]) -> Result<Tensor> {
        let n = frames.len();
        let cfg = &self.config;
        let dim = cfg.head_dim;
        let projection = |x: Tensor, name: &str| -> Result<Tensor> {
            let w = |suffix| self.weight(&format!("decoder.pre_transformer.{name}_proj.{suffix}"));
            Ok(x.matmul(&w("weight")?.t()?)?.broadcast_add(w("bias")?)?)
        };
        let mut x = projection(self.quantize(frames)?, "input")?;
        let inv = (0..dim)
            .step_by(2)
            .map(|i| 1.0 / (cfg.rope_theta as f32).powf(i as f32 / dim as f32))
            .collect::<Vec<_>>();
        let freq = Tensor::arange(0u32, n as u32, &Device::Cpu)?
            .to_dtype(DType::F32)?
            .unsqueeze(1)?
            .matmul(&Tensor::from_vec(inv, (1, dim / 2), &Device::Cpu)?)?;
        let cos = freq.cos()?.repeat((1, 2))?;
        let sin = freq.sin()?.repeat((1, 2))?;
        let mut mask = vec![f32::NEG_INFINITY; n * n];
        for (i, row) in mask.chunks_mut(n).enumerate() {
            row[(i + 1).saturating_sub(cfg.sliding_window)..=i].fill(0.);
        }
        let mask = Tensor::from_vec(mask, (n, n), &Device::Cpu)?;
        let norm = |x: &Tensor, w: &Tensor| -> Result<Tensor> {
            let rms = (x.sqr()?.mean_keepdim(D::Minus1)? + cfg.rms_norm_eps)?.sqrt()?;
            Ok(x.broadcast_div(&rms)?.broadcast_mul(w)?)
        };
        let rotate = |h: Tensor| -> Result<Tensor> {
            let first = h.narrow(3, 0, dim / 2)?;
            let second = h.narrow(3, dim / 2, dim / 2)?.neg()?;
            let rotated = Tensor::cat(&[second, first], 3)?;
            Ok(h.broadcast_mul(&cos)?.add(&rotated.broadcast_mul(&sin)?)?)
        };
        for i in 0..cfg.num_layers {
            let w = |name: &str| self.weight(&format!("decoder.pre_transformer.layers.{i}.{name}"));
            let linear = |h: &Tensor, name: &str| -> Result<Tensor> {
                Ok(h.matmul(&w(&format!("{name}_proj.weight"))?.t()?)?)
            };
            let h = norm(&x, w("input_layernorm.weight")?)?;
            let heads = |name| -> Result<Tensor> {
                Ok(linear(&h, name)?
                    .reshape((1, n, cfg.num_heads, dim))?
                    .transpose(1, 2)?)
            };
            let q = rotate(heads("self_attn.q")?)?;
            let k = rotate(heads("self_attn.k")?)?;
            let v = heads("self_attn.v")?.contiguous()?;
            let scores = (q.matmul(&k.transpose(2, 3)?.contiguous()?)? * (dim as f64).powf(-0.5))?;
            let scores = candle_nn::ops::softmax_last_dim(&scores.broadcast_add(&mask)?)?;
            let h = scores
                .matmul(&v)?
                .transpose(1, 2)?
                .reshape((n, cfg.num_heads * dim))?;
            x = x.add(
                &linear(&h, "self_attn.o")?.broadcast_mul(w("self_attn_layer_scale.scale")?)?,
            )?;
            let h = norm(&x, w("post_attention_layernorm.weight")?)?;
            let gate = candle_nn::ops::silu(&linear(&h, "mlp.gate")?)?;
            let h = gate.mul(&linear(&h, "mlp.up")?)?;
            x = x.add(&linear(&h, "mlp.down")?.broadcast_mul(w("mlp_layer_scale.scale")?)?)?;
        }
        let x = norm(&x, self.weight("decoder.pre_transformer.norm.weight")?)?;
        let mut x = projection(x, "output")?.unsqueeze(0)?.transpose(1, 2)?;
        for stage in &self.stages {
            x = stage.forward(&x)?;
        }
        Ok(self.initial.forward(&x)?.squeeze(0)?.t()?.contiguous()?)
    }

    pub(super) fn decode(
        &self,
        frames: &[Vec<u32>],
        cancel: &CancellationToken,
    ) -> Result<Vec<f32>> {
        ensure!(!cancel.is_cancelled(), "synthesis cancelled");
        let mut x = self.features(frames)?;
        for (i, &stride) in self.config.upsample_rates.iter().enumerate() {
            ensure!(!cancel.is_cancelled(), "synthesis cancelled");
            let block = format!("decoder.decoder.{}.block", i + 1);
            x = self.snake(&x, &format!("{block}.0"))?;
            x = self.upsample(&x, &format!("{block}.1.conv"), stride)?;
            for (j, dilation) in [1, 3, 9].into_iter().enumerate() {
                ensure!(!cancel.is_cancelled(), "synthesis cancelled");
                let unit = format!("{block}.{}", j + 2);
                let mut h = self.snake(&x, &format!("{unit}.act1"))?;
                h = self.causal(&h, &format!("{unit}.conv1.conv"), dilation, cancel)?;
                h = self.snake(&h, &format!("{unit}.act2"))?;
                let w = self.weight(&format!("{unit}.conv2.conv.weight"))?;
                let bias = self.weight(&format!("{unit}.conv2.conv.bias"))?;
                x = x.add(&h.matmul(&w.squeeze(2)?.t()?)?.broadcast_add(bias)?)?;
            }
        }
        x = self.snake(&x, "decoder.decoder.5")?;
        let pcm = self.causal(&x, "decoder.decoder.6.conv", 1, cancel)?;
        Ok(pcm.clamp(-1f32, 1f32)?.squeeze(1)?.to_vec1()?)
    }

    fn snake(&self, x: &Tensor, key: &str) -> Result<Tensor> {
        let (n, channels) = x.dims2()?;
        let alpha = self
            .weight(&format!("{key}.alpha"))?
            .exp()?
            .to_vec1::<f32>()?;
        let beta = (self.weight(&format!("{key}.beta"))?.exp()? + 1e-9)?
            .recip()?
            .to_vec1::<f32>()?;
        ensure!(
            alpha.len() == channels && beta.len() == channels,
            "invalid SnakeBeta weights"
        );
        let mut out = vec![0f32; n * channels];
        let (storage, layout) = x.storage_and_layout();
        let data = samples(&storage, layout)?;
        out.par_chunks_mut(channels)
            .zip(data.par_chunks(channels))
            .for_each(|(y, x)| {
                for c in 0..channels {
                    let s = (x[c] * alpha[c]).sin();
                    y[c] = x[c] + s * s * beta[c];
                }
            });
        Ok(Tensor::from_vec(out, (n, channels), &Device::Cpu)?)
    }

    fn upsample(&self, x: &Tensor, key: &str, stride: usize) -> Result<Tensor> {
        let w = self.weight(&format!("{key}.weight"))?;
        let bias = self.weight(&format!("{key}.bias"))?.to_vec1::<f32>()?;
        let (_, channels, kernel) = w.dims3()?;
        ensure!(
            kernel == stride * 2 && bias.len() == channels,
            "invalid upsampler weights"
        );
        let n = x.dim(0)? * stride;
        let col = x.matmul(&w.flatten_from(1)?)?;
        let (storage, layout) = col.storage_and_layout();
        let col = samples(&storage, layout)?;
        let mut out = vec![0f32; n * channels];
        // Exactly two overlapping windows, with the final right tail cropped.
        let width = channels * kernel;
        out.par_chunks_mut(channels)
            .enumerate()
            .for_each(|(t, row)| {
                let start = (t / stride) * width + t % stride;
                for c in 0..channels {
                    let i = start + c * kernel;
                    let prev = if t >= stride {
                        col[i - width + stride]
                    } else {
                        0.
                    };
                    row[c] = prev + col[i] + bias[c];
                }
            });
        Ok(Tensor::from_vec(out, (n, channels), &Device::Cpu)?)
    }

    fn causal(
        &self,
        x: &Tensor,
        key: &str,
        dilation: usize,
        cancel: &CancellationToken,
    ) -> Result<Tensor> {
        let w = self.weight(&format!("{key}.weight"))?;
        let bias = self.weight(&format!("{key}.bias"))?;
        // Limit im2col scratch to 32 MiB, even for the last (24 kHz) layer.
        let tile = (8 * 1024 * 1024 / (7 * x.dim(1)?)) / 128 * 128;
        causal_tiles(x, w, bias, dilation, tile, cancel)
    }
}

fn causal_tiles(
    x: &Tensor,
    w: &Tensor,
    bias: &Tensor,
    dilation: usize,
    tile: usize,
    cancel: &CancellationToken,
) -> Result<Tensor> {
    let (n, channels) = x.dims2()?;
    ensure!(
        tile > 0 && w.dim(2)? == 7 && w.dim(1)? == channels,
        "invalid causal kernel"
    );
    let w = w.flatten_from(1)?.t()?;
    let (storage, layout) = x.storage_and_layout();
    let input = samples(&storage, layout)?;
    let width = channels * 7;
    let mut tiles = Vec::new();
    for start in (0..n).step_by(tile) {
        ensure!(!cancel.is_cancelled(), "synthesis cancelled");
        let len = tile.min(n - start);
        let mut col = vec![0f32; len * width];
        col.par_chunks_mut(width).enumerate().for_each(|(i, row)| {
            let t = start + i;
            // Time is relative to the full passage, not the current tile.
            for j in 0..7 {
                if let Some(time) = t.checked_sub((6 - j) * dilation) {
                    let src = &input[time * channels..(time + 1) * channels];
                    for (taps, v) in row.chunks_exact_mut(7).zip(src) {
                        taps[j] = *v;
                    }
                }
            }
        });
        let col = Tensor::from_vec(col, (len, width), &Device::Cpu)?;
        tiles.push(col.matmul(&w)?.broadcast_add(bias)?);
    }
    Ok(Tensor::cat(&tiles, 0)?)
}

fn samples<'a>(storage: &'a Storage, layout: &candle_core::Layout) -> Result<&'a [f32]> {
    let Storage::Cpu(CpuStorage::F32(v)) = storage else {
        anyhow::bail!("expected F32 CPU waveform");
    };
    let (start, end) = layout
        .contiguous_offsets()
        .context("non-contiguous waveform")?;
    Ok(&v[start..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use candle_core::safetensors;
    use std::{path::Path, time::Instant};
    use talechime_qwen3_tts::models::codec::Decoder12Hz;

    #[test]
    fn causal_history_extends_across_tiles() -> Result<()> {
        let cpu = &Device::Cpu;
        let x = Tensor::arange(0f32, 202., cpu)?.reshape((101, 2))?;
        let w = Tensor::arange(0f32, 42., cpu)?.reshape((3, 2, 7))?;
        let bias = Tensor::new(&[1f32, -4., 3.], cpu)?;
        let cancel = CancellationToken::new();
        for dilation in [1, 3, 9] {
            let conv = CausalConv1d::from_weights(w.clone(), Some(bias.clone()), dilation)?;
            let expected = conv.forward(&x.t()?.unsqueeze(0)?)?.squeeze(0)?.t()?;
            let actual = causal_tiles(&x, &w, &bias, dilation, 16, &cancel)?;
            assert_eq!(actual.to_vec2::<f32>()?, expected.to_vec2::<f32>()?);
        }
        cancel.cancel();
        let err = causal_tiles(&x, &w, &bias, 1, 16, &cancel).unwrap_err();
        assert_eq!(err.to_string(), "synthesis cancelled");
        Ok(())
    }

    #[test]
    #[ignore = "requires local 0.6B CustomVoice speech tokenizer weights"]
    fn waveform_matches_original_across_attention_window() -> Result<()> {
        let path = std::env::var("TTS_TEST_MODEL")?;
        let mut w = safetensors::load(
            Path::new(&path).join("speech_tokenizer/model.safetensors"),
            &Device::Cpu,
        )?;
        w.retain(|key, _| key.starts_with("decoder."));
        let original = Decoder12Hz::from_weights(&w, Default::default())?;
        let waveform = Waveform::load(&w)?;
        let cancel = CancellationToken::new();
        assert!(waveform.decode(&[], &cancel).is_err());
        assert!(waveform.decode(&[vec![0; 15]], &cancel).is_err());
        for n in [1, 8, 100, 150] {
            let frames: Vec<Vec<u32>> = (0..n)
                .map(|i| {
                    (0..16)
                        .map(|j| {
                            let code = (i * 79 + j * 113) % 2048;
                            if j == 0 && code < 1024 {
                                code as u32 + 2048
                            } else {
                                code as u32
                            }
                        })
                        .collect()
                })
                .collect();
            let ids = frames.iter().flatten().map(|&x| i64::from(x)).collect();
            let codes = Tensor::from_vec(ids, (1, n, 16), &Device::Cpu)?.transpose(1, 2)?;
            let start = Instant::now();
            let actual = rayon::scope(|_| waveform.decode(&frames, &cancel))?;
            let optimized = start.elapsed();
            let start = Instant::now();
            let expected = original.decode(&codes)?.flatten_all()?.to_vec1::<f32>()?;
            eprintln!(
                "{n} frames: optimized {optimized:?}, original {:?}",
                start.elapsed()
            );
            assert_eq!(actual.len(), n * 1920);
            assert_eq!(actual.len(), expected.len());
            let diff = actual.iter().zip(expected).position(|(&x, y)| x != y);
            assert_eq!(diff, None, "{n} frames: first PCM difference");
        }
        cancel.cancel();
        assert!(waveform.decode(&[vec![0; 16]], &cancel).is_err());
        Ok(())
    }
}
