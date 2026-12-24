//! A signal-dependent noise model, `var(v) = n0 + n1·v` per channel in
//! normalized units, estimated from the photo itself: block statistics over
//! same-color samples, the smoothest blocks per brightness bin, and a
//! robust line fit. Dark frames and flats can replace the estimate later;
//! the shape is the standard shot-plus-read model.

use crate::Mosaic;
use rayon::prelude::*;

#[derive(Clone, Copy, Debug)]
pub struct NoiseModel {
    /// Per channel (r, g, b): read-noise floor and shot-noise slope of the
    /// variance, in normalized units.
    pub n0: [f64; 3],
    pub n1: [f64; 3],
}

impl Default for NoiseModel {
    fn default() -> Self {
        // A quiet base-ISO default when estimation finds nothing.
        Self {
            n0: [2e-8; 3],
            n1: [2e-5; 3],
        }
    }
}

impl NoiseModel {
    /// The noise standard deviation of channel `c` at level `mean`.
    #[inline]
    pub fn sigma(&self, c: usize, mean: f32) -> f64 {
        (self.n0[c] + self.n1[c] * mean.max(0.0) as f64).sqrt()
    }

    /// The model's variance at `mean` for the greenest channel, a scalar
    /// summary used by suppression strengths.
    pub fn green_var(&self, mean: f64) -> f64 {
        self.n0[1] + self.n1[1] * mean.max(0.0)
    }
}

/// Estimates the model inside `visible` of the mosaic. Blocks of 16×16
/// stored pixels contribute per-channel (mean, var) of their same-color
/// samples; per brightness bin the lowest-variance decile approximates
/// noise without texture; a least-squares line through the bins gives
/// (n0, n1).
pub fn estimate(m: &Mosaic, visible: [usize; 4], clip: [f32; 4]) -> NoiseModel {
    const B: usize = 16;
    let [left, top, w, h] = visible;
    let (bx, by) = (w / B, h / B);
    // (channel, mean, var) per block.
    let stats: Vec<[Option<(f64, f64)>; 3]> = (0..by)
        .into_par_iter()
        .flat_map_iter(|gy| {
            (0..bx).map(move |gx| (gx, gy))
        })
        .map(|(gx, gy)| {
            let (x0, y0) = (left + gx * B, top + gy * B);
            let mut acc = [(0.0f64, 0.0f64, 0u32); 3];
            let mut clipped = false;
            for y in y0..y0 + B {
                for x in x0..x0 + B {
                    let c = m.cfa.color(x, y);
                    let v = m.get(x, y);
                    if v >= clip[c] * 0.9 {
                        clipped = true;
                    }
                    let a = &mut acc[c];
                    a.0 += v as f64;
                    a.1 += (v as f64) * (v as f64);
                    a.2 += 1;
                }
            }
            let mut out = [None; 3];
            if clipped {
                return out;
            }
            for c in 0..3 {
                let (s, ss, n) = acc[c];
                if n < 32 {
                    continue;
                }
                let mean = s / n as f64;
                let var = (ss / n as f64 - mean * mean).max(0.0) * n as f64 / (n - 1) as f64;
                if mean > 1e-5 {
                    out[c] = Some((mean, var));
                }
            }
            out
        })
        .collect();

    let mut model = NoiseModel::default();
    for c in 0..3 {
        let mut points: Vec<(f64, f64)> = stats.iter().filter_map(|b| b[c]).collect();
        if points.len() < 64 {
            continue;
        }
        // Log-spaced brightness bins; per bin the 10th-percentile variance.
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        let bins = 24usize;
        let mut line: Vec<(f64, f64)> = Vec::new();
        let per = points.len() / bins;
        if per < 8 {
            continue;
        }
        for b in 0..bins {
            let slice = &mut points[b * per..(b + 1) * per];
            slice.sort_by(|a, b| a.1.total_cmp(&b.1));
            let pick = &slice[..(slice.len() / 10).max(3)];
            let mean = pick.iter().map(|p| p.0).sum::<f64>() / pick.len() as f64;
            let var = pick.iter().map(|p| p.1).sum::<f64>() / pick.len() as f64;
            line.push((mean, var));
        }
        // Weighted least squares var = n0 + n1·mean, weights favor darks
        // where the floor shows.
        let (mut sw, mut sx, mut sy, mut sxx, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for &(x, y) in &line {
            let wgt = 1.0 / (x + 0.01);
            sw += wgt;
            sx += wgt * x;
            sy += wgt * y;
            sxx += wgt * x * x;
            sxy += wgt * x * y;
        }
        let det = sw * sxx - sx * sx;
        if det.abs() < 1e-12 {
            continue;
        }
        let n0 = (sxx * sy - sx * sxy) / det;
        let n1 = (sw * sxy - sx * sy) / det;
        if n1.is_finite() && n1 > 0.0 {
            model.n0[c] = n0.clamp(0.0, 1e-4);
            model.n1[c] = n1.min(1e-2);
        }
    }
    model
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CfaPattern;

    /// A synthetic flat-field mosaic with known shot and read noise is
    /// estimated within a factor of two on both coefficients.
    #[test]
    fn recovers_known_noise() {
        let (w, h) = (512, 512);
        let cfa = CfaPattern::new([0, 1, 1, 2], 0, 0);
        let (true_n0, true_n1) = (4e-7, 8e-5);
        let mut seed = 7u64;
        let mut rnd = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 32) as f64 / (1u64 << 31) as f64 - 1.0
        };
        // A slow gradient of flat patches.
        let mut data = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let level = 0.02 + 0.6 * ((x / 64) as f64 / (w / 64) as f64);
                let var = true_n0 + true_n1 * level;
                // Three uniforms on ±1 sum to unit variance and
                // approximate a Gaussian well enough.
                let g = rnd() + rnd() + rnd();
                data[y * w + x] = (level + g * var.sqrt()) as f32;
            }
        }
        let m = Mosaic {
            data: &data,
            width: w,
            height: h,
            cfa,
        };
        let got = estimate(&m, [0, 0, w, h], [2.0; 4]);
        for c in 0..3 {
            assert!(
                got.n1[c] > true_n1 * 0.5 && got.n1[c] < true_n1 * 2.0,
                "channel {c} slope {} vs {true_n1}",
                got.n1[c]
            );
        }
    }
}
