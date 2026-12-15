//! One weight scan for up to ten independent single-token projections.
//! Only checkpoint weights are BF16; neither activations nor sums are rounded.

use anyhow::{ensure, Context, Result};
use candle_core::{CpuStorage, DType, Device, Storage, Tensor};
use rayon::prelude::*;

pub(super) const MAX_BATCH: usize = 10;

pub(super) fn supported() -> bool {
    is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")
}

pub(super) struct Projection {
    weights: Tensor,
}

impl Projection {
    pub(super) fn new(tensor: &Tensor) -> Result<Self> {
        let (rows, width) = tensor.dims2()?;
        ensure!(rows > 256, "expected a full-size model projection");
        ensure!(width > 0 && width % 64 == 0, "unexpected projection width");
        ensure!(tensor.dtype() == DType::BF16, "expected BF16 checkpoint");
        Ok(Self {
            weights: tensor.contiguous()?,
        })
    }

    pub(super) fn forward(&self, input: &Tensor) -> Result<Tensor> {
        let (batch, seq, width) = input.dims3()?;
        let (rows, cols) = self.weights.dims2()?;
        ensure!(seq == 1 && width == cols, "invalid decode input");
        // Borrow contiguous activations while packing the tiles. The first
        // predictor head can instead be a strided view of the prefill.
        let input = input.contiguous()?;
        let (storage, layout) = input.storage_and_layout();
        let Storage::Cpu(CpuStorage::F32(data)) = &*storage else {
            anyhow::bail!("expected F32 CPU activations");
        };
        let (start, end) = layout.contiguous_offsets().context("strided activations")?;
        let x = &data[start..end];
        let data = match batch {
            1 => self.apply::<1>(x, rows, width)?,
            2 => self.apply::<2>(x, rows, width)?,
            3 => self.apply::<3>(x, rows, width)?,
            4 => self.apply::<4>(x, rows, width)?,
            5 => self.apply::<5>(x, rows, width)?,
            6 => self.apply::<6>(x, rows, width)?,
            7 => self.apply::<7>(x, rows, width)?,
            8 => self.apply::<8>(x, rows, width)?,
            9 => self.apply::<9>(x, rows, width)?,
            MAX_BATCH => self.apply::<MAX_BATCH>(x, rows, width)?,
            _ => anyhow::bail!("invalid decode batch size"),
        };
        Ok(Tensor::from_vec(data, (batch, 1, rows), &Device::Cpu)?)
    }

    fn apply<const N: usize>(&self, input: &[f32], rows: usize, width: usize) -> Result<Vec<f32>> {
        let x = input.as_chunks::<64>().0;
        let blocks = width / 64;
        let tiles: Vec<[[f32; 64]; N]> = (0..blocks)
            .map(|i| std::array::from_fn(|b| x[b * blocks + i]))
            .collect();
        let mut output = vec![[0.; N]; rows];
        let chunk = rows.div_ceil(rayon::current_num_threads());
        let (storage, layout) = self.weights.storage_and_layout();
        let (start, end) = layout.contiguous_offsets().context("strided weights")?;
        let Storage::Cpu(CpuStorage::BF16(weights)) = &*storage else {
            anyhow::bail!("expected BF16 CPU weights");
        };
        output
            .par_chunks_mut(chunk)
            .zip(weights[start..end].par_chunks(chunk * width))
            .for_each(|(out, w)| {
                // SAFETY: check the selected kernel's features on the executing CPU.
                if N >= 9 && is_x86_feature_detected!("avx512f") {
                    unsafe {
                        project_wide(w, width, &tiles, out, |x| {
                            f32::from_bits(u32::from(x.to_bits()) << 16)
                        })
                    }
                } else {
                    assert!(supported());
                    unsafe {
                        project_rows(w, width, &tiles, out, |x| {
                            f32::from_bits(u32::from(x.to_bits()) << 16)
                        })
                    }
                }
            });
        if N == 1 {
            return Ok(output.into_flattened());
        }
        // The next layer consumes contiguous passages. Deinterleave the short
        // fixed-width rows directly rather than walking a strided tensor.
        let mut data = vec![0.; N * rows];
        for (i, column) in data.chunks_exact_mut(rows).enumerate() {
            for (dst, row) in column.iter_mut().zip(&output) {
                *dst = row[i];
            }
        }
        Ok(data)
    }
}

#[target_feature(enable = "avx2,fma")]
fn project_rows<T: Copy, const N: usize>(
    weights: &[T],
    width: usize,
    tiles: &[[[f32; 64]; N]],
    output: &mut [[f32; N]],
    unpack: impl Fn(T) -> f32,
) {
    for (row, dst) in weights.chunks_exact(width).zip(output) {
        let mut sums = [[0f32; 64]; N];
        for (tile, block) in tiles.iter().zip(row.as_chunks::<64>().0) {
            for j in 0..64 {
                let w = unpack(block[j]);
                for b in 0..N {
                    sums[b][j] = w.mul_add(tile[b][j], sums[b][j]);
                }
            }
        }
        *dst = sums.map(reduce);
    }
}

// At nine or ten passages, four 16-lane sums per passage no longer fit in
// 32 registers. Accumulate half of each 64-element block at a time instead.
#[target_feature(enable = "avx512f")]
fn project_wide<T: Copy, const N: usize>(
    weights: &[T],
    width: usize,
    tiles: &[[[f32; 64]; N]],
    output: &mut [[f32; N]],
    unpack: impl Fn(T) -> f32,
) {
    for (row, dst) in weights.chunks_exact(width).zip(output) {
        let mut sums = [[0f32; 64]; N];
        // The bounded range lets LLVM prove both halves fit and keep the
        // accumulators in registers; iterating [0, 32] can spill them.
        for part in 0..2 {
            let start = part * 32;
            let mut half = [[0f32; 32]; N];
            for (tile, block) in tiles.iter().zip(row.as_chunks::<64>().0) {
                for j in 0..32 {
                    let w = unpack(block[start + j]);
                    for b in 0..N {
                        half[b][j] = w.mul_add(tile[b][start + j], half[b][j]);
                    }
                }
            }
            for b in 0..N {
                sums[b][start..start + 32].copy_from_slice(&half[b]);
            }
        }
        *dst = sums.map(reduce);
    }
}

// Match gemm 0.19's F32 AVX2 GEMV: eight accumulators of eight lanes,
// pairwise reduction first, then sum lanes in order. Changing the addition
// order can change an argmax later in the frame.
#[inline(always)]
fn reduce(v: [f32; 64]) -> f32 {
    (0..8)
        .map(|i| {
            ((v[i] + v[i + 8]) + (v[i + 16] + v[i + 24]))
                + ((v[i + 32] + v[i + 40]) + (v[i + 48] + v[i + 56]))
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_incompatible_weights_and_inputs_before_simd() -> Result<()> {
        let cpu = &Device::Cpu;
        for (rows, width, dtype) in [
            (256, 64, DType::BF16),
            (512, 65, DType::BF16),
            (512, 64, DType::F32),
        ] {
            assert!(Projection::new(&Tensor::zeros((rows, width), dtype, cpu)?).is_err());
        }
        let projection = Projection::new(&Tensor::zeros((512, 64), DType::BF16, cpu)?)?;
        for shape in [(MAX_BATCH + 1, 1, 64), (1, 2, 64), (1, 1, 128)] {
            let input = Tensor::zeros(shape, DType::F32, cpu)?;
            assert!(projection.forward(&input).is_err());
        }
        Ok(())
    }

    #[test]
    fn wide_and_avx2_kernels_match_for_nine_and_ten_passages() {
        if !supported() || !is_x86_feature_detected!("avx512f") {
            return;
        }
        fn check<const N: usize>() {
            let width = 3 * 64;
            let weights = (0..5 * width)
                .map(|i| (i as f32 * 0.31).sin())
                .collect::<Vec<_>>();
            let tiles: [[[f32; 64]; N]; 3] = std::array::from_fn(|i| {
                std::array::from_fn(|b| std::array::from_fn(|j| ((i + b * 3 + j) as f32).cos()))
            });
            let mut expected = [[0.; N]; 5];
            let mut actual = [[0.; N]; 5];
            // SAFETY: both kernels' target features were checked above.
            unsafe {
                project_rows(&weights, width, &tiles, &mut expected, |x| x);
                project_wide(&weights, width, &tiles, &mut actual, |x| x);
            }
            assert_eq!(actual, expected);
        }
        check::<9>();
        check::<10>();
    }

    #[test]
    fn batched_rows_match_independent_candle_projections() -> Result<()> {
        if !supported() {
            return Ok(());
        }
        for width in [1024, 2048, 3072] {
            // gemm dispatches <= 256 outputs to a different small-matrix kernel.
            let w = Tensor::randn(0f32, 0.1, (1024, width), &Device::Cpu)?.to_dtype(DType::BF16)?;
            let projection = Projection::new(&w)?;
            let wt = w.to_dtype(DType::F32)?.t()?;
            for batch in 1..=MAX_BATCH {
                let x =
                    Tensor::randn(0f32, 1., (batch, 2, width), &Device::Cpu)?.narrow(1, 1, 1)?;
                let actual = projection.forward(&x)?.to_vec3::<f32>()?;
                for (i, row) in actual.iter().enumerate() {
                    assert_eq!(*row, x.get(i)?.matmul(&wt)?.to_vec2::<f32>()?);
                }
            }
        }
        Ok(())
    }
}
