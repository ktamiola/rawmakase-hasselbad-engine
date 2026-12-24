//! Zhang–Wu directional LMMSE demosaicing (IEEE TIP 2005), implemented
//! from the paper. The green–chroma difference signal is estimated along
//! rows and columns with Hamilton–Adams filters, denoised by a local
//! linear minimum mean-square-error shrinkage, and the two directions are
//! fused by their a-posteriori error variances. The measured noise model
//! feeds the shrinkage, which is what makes this method strong at high
//! ISO.

use crate::noise::NoiseModel;
use crate::{Mosaic, RgbImage};
use rayon::prelude::*;

/// The 1D directional estimate of (G − C) at every site: the five-tap
/// Hamilton–Adams form, sign-flipped on green sites.
#[inline]
fn diff5(a: f32, b: f32, c: f32, d: f32, e: f32, green_site: bool) -> f32 {
    let v = (-a + 2.0 * b - 2.0 * c + 2.0 * d - e) * 0.25;
    if green_site { -v } else { v }
}

/// The 9-tap smoothing filter the paper applies to each directional
/// difference before the moment estimates (a near-Gaussian).
const SMOOTH: [f32; 9] = [
    0.0125, 0.045, 0.1125, 0.18, 0.30, 0.18, 0.1125, 0.045, 0.0125,
];

pub fn lmmse(m: &Mosaic, noise: &NoiseModel) -> RgbImage {
    let (w, h) = (m.width, m.height);
    let n = w * h;
    // Directional difference estimates.
    let mut dh = vec![0f32; n];
    let mut dv = vec![0f32; n];
    dh.par_chunks_mut(w)
        .zip(dv.par_chunks_mut(w))
        .enumerate()
        .for_each(|(y, (dh_row, dv_row))| {
            let yi = y as isize;
            for x in 0..w {
                let xi = x as isize;
                let green = m.cfa.color(x, y) == 1;
                dh_row[x] = diff5(
                    m.get_m(xi - 2, yi),
                    m.get_m(xi - 1, yi),
                    m.get(x, y),
                    m.get_m(xi + 1, yi),
                    m.get_m(xi + 2, yi),
                    green,
                );
                dv_row[x] = diff5(
                    m.get_m(xi, yi - 2),
                    m.get_m(xi, yi - 1),
                    m.get(x, y),
                    m.get_m(xi, yi + 1),
                    m.get_m(xi, yi + 2),
                    green,
                );
            }
        });

    // Smoothed versions along each direction.
    let smooth_h = |src: &[f32]| -> Vec<f32> {
        let mut out = vec![0f32; n];
        out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let mut s = 0.0;
                for (k, c) in SMOOTH.iter().enumerate() {
                    s += c * src[y * w + crate::mirror(x as isize + k as isize - 4, w)];
                }
                row[x] = s;
            }
        });
        out
    };
    let smooth_v = |src: &[f32]| -> Vec<f32> {
        let mut out = vec![0f32; n];
        out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let mut s = 0.0;
                for (k, c) in SMOOTH.iter().enumerate() {
                    s += c * src[crate::mirror(y as isize + k as isize - 4, h) * w + x];
                }
                row[x] = s;
            }
        });
        out
    };
    let gh = smooth_h(&dh);
    let gv = smooth_v(&dv);

    // LMMSE refinement and fusion. The difference signal's noise variance
    // under the five-tap filter is 0.875·σ², doubled because it mixes two
    // channels; the moment window is ±4 along the direction.
    let mut green = vec![0f32; n];
    let noise_slope = (noise.n1[0] + 2.0 * noise.n1[1] + noise.n1[2]) as f32 / 4.0;
    let noise_floor = (noise.n0[0] + 2.0 * noise.n0[1] + noise.n0[2]) as f32 / 4.0;
    green
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, out_row)| {
            let yi = y as isize;
            for x in 0..w {
                let v = m.get(x, y);
                if m.cfa.color(x, y) == 1 {
                    out_row[x] = v;
                    continue;
                }
                let xi = x as isize;
                let level = v.max(0.0);
                let sigma2 = 1.75 * (noise_floor + noise_slope * level) + 1e-9;
                let refine = |raw: &[f32], smooth: &[f32], horizontal: bool| -> (f32, f32) {
                    let (mut mean, mut var_s, mut var_n) = (0f32, 0f32, 0f32);
                    for k in -4isize..=4 {
                        let idx = if horizontal {
                            yi as usize * w + crate::mirror(xi + k, w)
                        } else {
                            crate::mirror(yi + k, h) * w + x
                        };
                        mean += smooth[idx];
                    }
                    mean /= 9.0;
                    for k in -4isize..=4 {
                        let idx = if horizontal {
                            yi as usize * w + crate::mirror(xi + k, w)
                        } else {
                            crate::mirror(yi + k, h) * w + x
                        };
                        let s = smooth[idx] - mean;
                        var_s += s * s;
                        let r = raw[idx] - smooth[idx];
                        var_n += r * r;
                    }
                    var_s /= 9.0;
                    var_n = var_n / 9.0 + sigma2;
                    let here = y * w + x;
                    let shrink = var_s / (var_s + var_n);
                    let est = smooth[here] + shrink * (raw[here] - smooth[here]);
                    // A-posteriori error of the LMMSE estimate.
                    let err = var_s * var_n / (var_s + var_n) + 1e-10;
                    (est, err)
                };
                let (eh, err_h) = refine(&dh, &gh, true);
                let (ev, err_v) = refine(&dv, &gv, false);
                let d = (eh * err_v + ev * err_h) / (err_h + err_v);
                out_row[x] = v + d;
            }
        });

    super::fill_rb_from_green(m, &green)
}
