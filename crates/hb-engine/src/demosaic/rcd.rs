//! Ratio-corrected demosaicing, written from Luis Sanz Rodríguez's
//! published description of the RCD method (directional discrimination on
//! the CFA, a 3×3 low-pass field, ratio-corrected green estimates, and
//! color-difference chroma). This is a clean-room implementation from the
//! method text: the reference implementation is GPL-3.0 and was not read.

use crate::{Mosaic, RgbImage};
use rayon::prelude::*;

pub fn rcd(m: &Mosaic) -> RgbImage {
    let (w, h) = (m.width, m.height);
    let n = w * h;

    // The low-pass field: [1 2 1; 2 4 2; 1 2 1]/16 over the CFA. It is a
    // stable luminance-like surface the ratios are corrected against.
    let mut z = vec![0f32; n];
    z.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let yi = y as isize;
        for (x, o) in row.iter_mut().enumerate() {
            let xi = x as isize;
            let at = |dx: isize, dy: isize| m.get_m(xi + dx, yi + dy);
            *o = (4.0 * at(0, 0)
                + 2.0 * (at(-1, 0) + at(1, 0) + at(0, -1) + at(0, 1))
                + at(-1, -1)
                + at(1, -1)
                + at(-1, 1)
                + at(1, 1))
                / 16.0;
        }
    });
    let z_at = |x: isize, y: isize| z[crate::mirror(y, h) * w + crate::mirror(x, w)];

    // Directional 1D gradients on the CFA, then aggregated across three
    // parallel lines for discriminational strength.
    let mut gh = vec![0f32; n];
    let mut gv = vec![0f32; n];
    gh.par_chunks_mut(w)
        .zip(gv.par_chunks_mut(w))
        .enumerate()
        .for_each(|(y, (gh_row, gv_row))| {
            let yi = y as isize;
            for x in 0..w {
                let xi = x as isize;
                let at = |dx: isize, dy: isize| m.get_m(xi + dx, yi + dy);
                gh_row[x] = (at(-1, 0) - at(1, 0)).abs()
                    + (2.0 * at(0, 0) - at(-2, 0) - at(2, 0)).abs();
                gv_row[x] = (at(0, -1) - at(0, 1)).abs()
                    + (2.0 * at(0, 0) - at(0, -2) - at(0, 2)).abs();
            }
        });
    let agg = |g: &[f32], horizontal: bool| -> Vec<f32> {
        let mut out = vec![0f32; n];
        out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let yi = y as isize;
            for (x, o) in row.iter_mut().enumerate() {
                let xi = x as isize;
                let pick = |dx: isize, dy: isize| {
                    g[crate::mirror(yi + dy, h) * w + crate::mirror(xi + dx, w)]
                };
                // Three parallel lines: the perpendicular neighbors.
                *o = if horizontal {
                    pick(0, -1) + 2.0 * pick(0, 0) + pick(0, 1)
                } else {
                    pick(-1, 0) + 2.0 * pick(0, 0) + pick(1, 0)
                };
            }
        });
        out
    };
    let gh = agg(&gh, true);
    let gv = agg(&gv, false);

    // Green at chroma sites: ratio-corrected cardinal estimates blended by
    // the directional discrimination.
    let mut green = vec![0f32; n];
    green
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, row)| {
            let yi = y as isize;
            for x in 0..w {
                let v = m.get(x, y);
                if m.cfa.color(x, y) == 1 {
                    row[x] = v;
                    continue;
                }
                let xi = x as isize;
                let g_at = |dx: isize, dy: isize| m.get_m(xi + dx, yi + dy);
                // Ratio-corrected estimate from one neighbor: the green
                // one step away scaled by the low-pass field's change over
                // the two-step span, which cancels chroma structure.
                let est = |dx: isize, dy: isize| -> f32 {
                    let z0 = z_at(xi, yi);
                    let z2 = z_at(xi + 2 * dx, yi + 2 * dy);
                    let ratio = ((z0 - z2) / (z0 + z2).max(1e-5)).clamp(-0.6, 0.6);
                    g_at(dx, dy) * (1.0 + ratio)
                };
                let weight = |dx: isize, dy: isize| -> f32 {
                    let dz = (z_at(xi, yi) - z_at(xi + 2 * dx, yi + 2 * dy)).abs();
                    let dg = (g_at(dx, dy) - g_at(-3 * dx, -3 * dy)).abs();
                    1.0 / (1e-5 + dz * dz + 0.25 * dg * dg)
                };
                let (aw, ae) = (weight(-1, 0), weight(1, 0));
                let (an, as_) = (weight(0, -1), weight(0, 1));
                let eh = (est(-1, 0) * aw + est(1, 0) * ae) / (aw + ae);
                let ev = (est(0, -1) * an + est(0, 1) * as_) / (an + as_);
                let (gh2, gv2) = {
                    let i = y * w + x;
                    (gh[i] * gh[i], gv[i] * gv[i])
                };
                // Strong horizontal variation means the edge runs
                // vertically: weight the vertical estimate.
                let wv = gh2 / (gh2 + gv2 + 1e-12);
                let mut g = wv * ev + (1.0 - wv) * eh;
                // A soft clamp against overshoot beyond the neighbors.
                let lo = g_at(-1, 0).min(g_at(1, 0)).min(g_at(0, -1)).min(g_at(0, 1));
                let hi = g_at(-1, 0).max(g_at(1, 0)).max(g_at(0, -1)).max(g_at(0, 1));
                let range = (hi - lo).max(1e-5);
                g = g.clamp(lo - 0.25 * range, hi + 0.25 * range);
                row[x] = g;
            }
        });

    super::fill_rb_from_green(m, &green)
}
