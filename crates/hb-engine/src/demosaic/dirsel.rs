//! Directional demosaicing with a-posteriori selection, after Menon,
//! Andriani and Calvagno's DDFAPD (2007): full horizontal and vertical
//! Hamilton–Adams green reconstructions, a classifier on the smoothness of
//! the resulting color-difference fields, and a soft choice between the
//! two directions.

use crate::{Mosaic, RgbImage};
use rayon::prelude::*;

pub fn dirsel(m: &Mosaic) -> RgbImage {
    let (w, h) = (m.width, m.height);
    let n = w * h;

    // Directional green at chroma sites (Hamilton–Adams five-tap).
    let mut g_h = vec![0f32; n];
    let mut g_v = vec![0f32; n];
    g_h.par_chunks_mut(w)
        .zip(g_v.par_chunks_mut(w))
        .enumerate()
        .for_each(|(y, (gh_row, gv_row))| {
            let yi = y as isize;
            for x in 0..w {
                let v = m.get(x, y);
                if m.cfa.color(x, y) == 1 {
                    gh_row[x] = v;
                    gv_row[x] = v;
                    continue;
                }
                let xi = x as isize;
                let at = |dx: isize, dy: isize| m.get_m(xi + dx, yi + dy);
                gh_row[x] = 0.5 * (at(-1, 0) + at(1, 0))
                    + 0.25 * (2.0 * v - at(-2, 0) - at(2, 0));
                gv_row[x] = 0.5 * (at(0, -1) + at(0, 1))
                    + 0.25 * (2.0 * v - at(0, -2) - at(0, 2));
            }
        });

    // Color-difference fields at chroma sites for each direction.
    let mut c_h = vec![0f32; n];
    let mut c_v = vec![0f32; n];
    c_h.par_chunks_mut(w)
        .zip(c_v.par_chunks_mut(w))
        .enumerate()
        .for_each(|(y, (ch_row, cv_row))| {
            for x in 0..w {
                if m.cfa.color(x, y) != 1 {
                    let v = m.get(x, y);
                    ch_row[x] = g_h[y * w + x] - v;
                    cv_row[x] = g_v[y * w + x] - v;
                }
            }
        });

    // Classifier: the total variation of each difference field along its
    // own direction, over a 5-site window of same-parity columns/rows
    // (chroma sites sit two apart).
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
                let ch_at = |dx: isize, dy: isize| {
                    c_h[crate::mirror(yi + dy, h) * w + crate::mirror(xi + dx, w)]
                };
                let cv_at = |dx: isize, dy: isize| {
                    c_v[crate::mirror(yi + dy, h) * w + crate::mirror(xi + dx, w)]
                };
                // Gradients of the difference fields; chroma sites repeat
                // every 2 columns along a row (and rows along a column),
                // and the neighboring row/column of the other chroma also
                // carries differences, one pixel diagonal away.
                let mut dh = 0.0;
                let mut dv = 0.0;
                for t in [-2isize, 0, 2] {
                    dh += (ch_at(t, 0) - ch_at(t - 2, 0)).abs()
                        + (ch_at(t - 1, -1) - ch_at(t - 3, -1)).abs();
                    dv += (cv_at(0, t) - cv_at(0, t - 2)).abs()
                        + (cv_at(-1, t - 1) - cv_at(-1, t - 3)).abs();
                }
                // Soft selection: hard pick when one side clearly wins,
                // blend when they are close.
                let s = dv / (dh + dv + 1e-9);
                let wgt_h = if s > 0.7 {
                    1.0
                } else if s < 0.3 {
                    0.0
                } else {
                    (s - 0.3) / 0.4
                };
                row[x] = wgt_h * g_h[y * w + x] + (1.0 - wgt_h) * g_v[y * w + x];
            }
        });

    let mut out = super::fill_rb_from_green(m, &green);

    // One refinement pass: median of the color differences in a 3×3 cross,
    // which removes isolated wrong-direction picks (Menon's refinement
    // steps serve the same purpose).
    let snapshot: Vec<[f32; 3]> = out.data.clone();
    let px_at = |x: isize, y: isize| -> [f32; 3] {
        snapshot[crate::mirror(y, h) * w + crate::mirror(x, w)]
    };
    out.data
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, row)| {
            let yi = y as isize;
            for (x, px) in row.iter_mut().enumerate() {
                let xi = x as isize;
                let c = m.cfa.color(x, y);
                if c == 1 {
                    continue;
                }
                let mut dr = [0f32; 5];
                let mut db = [0f32; 5];
                for (i, (dx, dy)) in [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)]
                    .into_iter()
                    .enumerate()
                {
                    let p = px_at(xi + dx, yi + dy);
                    dr[i] = p[0] - p[1];
                    db[i] = p[2] - p[1];
                }
                dr.sort_by(f32::total_cmp);
                db.sort_by(f32::total_cmp);
                let g = px[1];
                // The measured chroma sample stays exact.
                if c == 0 {
                    px[2] = g + db[2];
                } else {
                    px[0] = g + dr[2];
                }
            }
        });
    out
}
