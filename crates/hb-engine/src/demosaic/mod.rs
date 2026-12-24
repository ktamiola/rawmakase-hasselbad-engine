//! Demosaicing algorithms. All take a white-balanced mosaic and return
//! interleaved RGB at the stored size; borders are mirrored. Negative
//! (below-black) noise passes through linearly so deep shadows keep their
//! zero-mean noise, as the host app's pipeline expects.

use crate::noise::NoiseModel;
use crate::{Mosaic, RgbImage};

mod bilinear;
mod dirsel;
mod lmmse;
mod malvar;
mod rcd;

pub use bilinear::bilinear;
pub use dirsel::dirsel;
pub use lmmse::lmmse;
pub use malvar::malvar;
pub use rcd::rcd;

/// The demosaicing methods the harness compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algo {
    Bilinear,
    Malvar,
    Lmmse,
    Rcd,
    DirSel,
}

impl Algo {
    pub const ALL: [Algo; 5] = [
        Algo::Bilinear,
        Algo::Malvar,
        Algo::Lmmse,
        Algo::Rcd,
        Algo::DirSel,
    ];
    pub fn name(&self) -> &'static str {
        match self {
            Algo::Bilinear => "bilinear",
            Algo::Malvar => "malvar",
            Algo::Lmmse => "lmmse",
            Algo::Rcd => "rcd",
            Algo::DirSel => "dirsel",
        }
    }
    pub fn parse(s: &str) -> Option<Algo> {
        Algo::ALL.into_iter().find(|a| a.name() == s)
    }
}

/// Runs `algo` over the mosaic. The noise model steers LMMSE's shrinkage;
/// others ignore it.
pub fn run(algo: Algo, m: &Mosaic, noise: &NoiseModel) -> RgbImage {
    match algo {
        Algo::Bilinear => bilinear(m),
        Algo::Malvar => malvar(m),
        Algo::Lmmse => lmmse(m, noise),
        Algo::Rcd => rcd(m),
        Algo::DirSel => dirsel(m),
    }
}

/// Fills red and blue from a finished green plane by gradient-weighted
/// interpolation of color differences: first at opposite-chroma sites
/// (diagonal neighbors), then at green sites (cross neighbors). Shared by
/// the directional methods.
pub(crate) fn fill_rb_from_green(m: &Mosaic, green: &[f32]) -> RgbImage {
    use rayon::prelude::*;
    let (w, h) = (m.width, m.height);
    let mut out = RgbImage::new(w, h);
    let g_at = |x: isize, y: isize| -> f32 {
        green[crate::mirror(y, h) * w + crate::mirror(x, w)]
    };
    // Pass 1: both chroma channels at every chroma site.
    let mut diff = vec![[0f32; 2]; w * h]; // (R−G, B−G) where known
    diff.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, d) in row.iter_mut().enumerate() {
            let c = m.cfa.color(x, y);
            if c != 1 {
                let v = m.get(x, y) - green[y * w + x];
                d[if c == 0 { 0 } else { 1 }] = v;
            }
        }
    });
    let diff_at = |x: isize, y: isize| -> [f32; 2] {
        diff[crate::mirror(y, h) * w + crate::mirror(x, w)]
    };
    let mut full = vec![[0f32; 2]; w * h];
    full.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let yi = y as isize;
        for (x, o) in row.iter_mut().enumerate() {
            let xi = x as isize;
            let c = m.cfa.color(x, y);
            match c {
                1 => continue,
                own => {
                    // Slot 0 holds R−G, slot 1 holds B−G.
                    let slot = if own == 0 { 0 } else { 1 };
                    let other = 1 - slot;
                    // Same-color difference is exact here.
                    o[slot] = diff[y * w + x][slot];
                    // The other chroma lives on the diagonals; weight the
                    // two diagonal directions by green smoothness.
                    let d_nw = diff_at(xi - 1, yi - 1)[other];
                    let d_se = diff_at(xi + 1, yi + 1)[other];
                    let d_ne = diff_at(xi + 1, yi - 1)[other];
                    let d_sw = diff_at(xi - 1, yi + 1)[other];
                    let gp = (g_at(xi - 1, yi - 1) - g_at(xi + 1, yi + 1)).abs();
                    let gq = (g_at(xi + 1, yi - 1) - g_at(xi - 1, yi + 1)).abs();
                    let wp = 1.0 / (1e-4 + gq * gq);
                    let wq = 1.0 / (1e-4 + gp * gp);
                    // P runs NW–SE, judged smooth when its endpoints agree.
                    let p = 0.5 * (d_nw + d_se);
                    let q = 0.5 * (d_ne + d_sw);
                    o[other] = (p * wq + q * wp) / (wp + wq);
                }
            }
        }
    });
    let full_at = |x: isize, y: isize| -> [f32; 2] {
        full[crate::mirror(y, h) * w + crate::mirror(x, w)]
    };
    out.data
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, row)| {
            let yi = y as isize;
            for (x, px) in row.iter_mut().enumerate() {
                let xi = x as isize;
                let g = green[y * w + x];
                let c = m.cfa.color(x, y);
                if c == 1 {
                    // Cross neighbors all carry both differences now.
                    let l = full_at(xi - 1, yi);
                    let r = full_at(xi + 1, yi);
                    let u = full_at(xi, yi - 1);
                    let d = full_at(xi, yi + 1);
                    let gh = (g_at(xi - 1, yi) - g_at(xi + 1, yi)).abs();
                    let gv = (g_at(xi, yi - 1) - g_at(xi, yi + 1)).abs();
                    let wh = 1.0 / (1e-4 + gh * gh);
                    let wv = 1.0 / (1e-4 + gv * gv);
                    let mut rgb = [0f32; 3];
                    rgb[1] = m.get(x, y);
                    for k in 0..2 {
                        let hv = 0.5 * (l[k] + r[k]);
                        let vv = 0.5 * (u[k] + d[k]);
                        rgb[if k == 0 { 0 } else { 2 }] =
                            g + (hv * wh + vv * wv) / (wh + wv);
                    }
                    *px = rgb;
                } else {
                    let f = full[y * w + x];
                    *px = [g + f[0], g, g + f[1]];
                    px[if c == 0 { 0 } else { 2 }] = m.get(x, y);
                }
            }
        });
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CfaPattern;

    /// Mosaics a smooth RGB field and checks each algorithm reconstructs
    /// it closely (smooth fields are where every demosaic must be exact).
    #[test]
    fn all_algorithms_reconstruct_smooth_fields() {
        let (w, h) = (64, 48);
        let cfa = CfaPattern::new([0, 1, 1, 2], 0, 0);
        let truth: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                let t = (x * 0.05).sin() * 0.1 + (y * 0.04).cos() * 0.1;
                [0.4 + t, 0.5 + 0.5 * t, 0.3 - 0.4 * t]
            })
            .collect();
        let mosaic: Vec<f32> = (0..w * h)
            .map(|i| truth[i][cfa.color(i % w, i / w)])
            .collect();
        let m = Mosaic {
            data: &mosaic,
            width: w,
            height: h,
            cfa,
        };
        let noise = NoiseModel::default();
        for algo in Algo::ALL {
            let got = run(algo, &m, &noise);
            let mut worst = 0f32;
            for y in 8..h - 8 {
                for x in 8..w - 8 {
                    let a = got.at(x, y);
                    let b = truth[y * w + x];
                    for c in 0..3 {
                        worst = worst.max((a[c] - b[c]).abs());
                    }
                }
            }
            assert!(
                worst < 0.02,
                "{}: worst error {worst} on a smooth field",
                algo.name()
            );
        }
    }

    /// Sample sites must pass through exactly (no algorithm may alter a
    /// measured value).
    #[test]
    fn measured_samples_pass_through() {
        let (w, h) = (32, 32);
        let cfa = CfaPattern::new([0, 1, 1, 2], 0, 0);
        let mosaic: Vec<f32> = (0..w * h).map(|i| (i % 97) as f32 / 97.0).collect();
        let m = Mosaic {
            data: &mosaic,
            width: w,
            height: h,
            cfa,
        };
        for algo in Algo::ALL {
            let got = run(algo, &m, &NoiseModel::default());
            for y in 4..h - 4 {
                for x in 4..w - 4 {
                    let c = cfa.color(x, y);
                    let v = got.at(x, y)[c];
                    assert!(
                        (v - mosaic[y * w + x]).abs() < 1e-6,
                        "{} changed a sample at {x},{y}",
                        algo.name()
                    );
                }
            }
        }
    }
}
