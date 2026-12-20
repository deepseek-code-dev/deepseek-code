//! Optional 8-row × 32-output residual convolution. Keep the original
//! GEMM for partial tiles: even its choice of reduction can depend on m*n.

use super::{project, samples, Rhs};
use anyhow::Result;
use candle_core::Tensor;

const ROWS: usize = 8;
const COLS: usize = 32;

pub(super) struct Panels {
    data: Vec<[f32; COLS]>,
    depth: usize,
}

impl Panels {
    pub(super) fn new(w: &Tensor) -> Result<Option<Self>> {
        let (n, channels, taps) = w.dims3()?;
        if !is_x86_feature_detected!("avx512f")
            || !matches!(n, 96 | 192 | 384 | 768)
            || channels != n
            || !matches!(taps, 1 | 7)
        {
            return Ok(None);
        }
        let k = channels * taps;
        let (storage, layout) = w.storage_and_layout();
        let weights = samples(&storage, layout)?;
        let mut data = Vec::new();
        if data.try_reserve_exact(weights.len() / COLS).is_err() {
            return Ok(None);
        }
        data.resize(weights.len() / COLS, [0.; COLS]);
        for (panel, rows) in data.chunks_exact_mut(k).zip(weights.chunks_exact(COLS * k)) {
            for (c, row) in rows.chunks_exact(k).enumerate() {
                for (packed, value) in panel.iter_mut().zip(row) {
                    packed[c] = *value;
                }
            }
        }
        let packed = Self { data, depth: k };
        // gemm 0.19 balances the reduction blocks using the CPU's cache
        // geometry. Check each real matrix before trusting a 512-deep limit.
        let probe: Vec<_> = (0..ROWS * k).map(|i| (i as f32).sin()).collect();
        let mut expected = vec![0.; ROWS * n];
        project(&probe, weights, &mut expected, k, n, Rhs::Conv(None))?;
        let mut actual = vec![0.; ROWS * n];
        let matches = packed.apply(&probe, &mut actual, k, n)
            && actual
                .iter()
                .zip(expected)
                .all(|(a, b)| a.to_bits() == b.to_bits());
        Ok(matches.then_some(packed))
    }

    pub(super) fn apply(&self, x: &[f32], dst: &mut [f32], k: usize, n: usize) -> bool {
        if k != self.depth
            || n * k != self.data.len() * COLS
            || dst.len() % (ROWS * n) != 0
            || !is_x86_feature_detected!("avx512f")
        {
            return false;
        }
        // SAFETY: feature checked above. All data accesses use bounded slices.
        unsafe { self.multiply(x, dst, k, n) };
        true
    }

    #[target_feature(enable = "avx512f")]
    fn multiply(&self, x: &[f32], dst: &mut [f32], k: usize, n: usize) {
        let kc = k.div_ceil(k.div_ceil(512));
        for i in (0..k).step_by(kc) {
            let depth = kc.min(k - i);
            for (p, panel) in self.data.chunks_exact(k).enumerate() {
                let b = &panel[i..i + depth];
                for (a, out) in x.chunks_exact(ROWS * k).zip(dst.chunks_exact_mut(ROWS * n)) {
                    let a: [_; ROWS] = std::array::from_fn(|r| &a[r * k + i..][..depth]);
                    let mut sums = [[0f32; COLS]; ROWS];
                    // Vectorize over independent columns, not the reduction.
                    for j in 0..depth {
                        for r in 0..ROWS {
                            let v = a[r][j];
                            for c in 0..COLS {
                                sums[r][c] = v.mul_add(b[j][c], sums[r][c]);
                            }
                        }
                    }
                    for r in 0..ROWS {
                        let col = &mut out[r * n + p * COLS..][..COLS];
                        if i == 0 {
                            col.copy_from_slice(&sums[r]);
                        } else {
                            for c in 0..COLS {
                                col[c] += sums[r][c];
                            }
                        }
                    }
                }
            }
        }
    }
}
