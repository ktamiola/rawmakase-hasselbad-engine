//! Highlight reconstruction: clipped channels are rebuilt from the colors
//! around them instead of fading to neutral. A masked multiscale pyramid
//! of unclipped color propagates a chroma prior into the clipped region;
//! each pixel's unclipped channels then scale that prior into place, so
//! gradients the surviving channels carry stay intact. Values rise above
//! 1.0 and are kept — the DNG writer stores them as headroom.

use crate::raw::RawImage;
use crate::{Mosaic, RgbImage};
use rayon::prelude::*;

/// Per-pixel clip mask bits, channel c clipped → bit c.
pub fn clip_mask(raw: &RawImage) -> Vec<u8> {
    let (w, h) = (raw.width, raw.height);
    let m = raw.mosaic_view();
    // Mark mosaic sites at their channel's clip, then dilate by one pixel
    // (demosaicing smears a clipped sample into its neighbors).
    let mut site = vec![0u8; w * h];
    let guard = 0.995;
    site.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let c4 = raw.cfa.channel4(x, y);
            let c = if c4 == 3 { 1 } else { c4 };
            if m.get(x, y) >= raw.clip[c4] * guard {
                *o = 1 << c;
            }
        }
    });
    let site_at =
        |x: isize, y: isize| site[crate::mirror(y, h) * w + crate::mirror(x, w)];
    let mut mask = vec![0u8; w * h];
    mask.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let yi = y as isize;
        for (x, o) in row.iter_mut().enumerate() {
            let xi = x as isize;
            let mut bits = 0u8;
            for dy in -1isize..=1 {
                for dx in -1isize..=1 {
                    bits |= site_at(xi + dx, yi + dy);
                }
            }
            *o = bits;
        }
    });
    mask
}

/// Reconstructs clipped highlights of the white-balanced image in place.
/// `clip_bal` is the white-balanced clip level per channel; `mask` comes
/// from [`clip_mask`]. `neutral_pull` (0–1) blends the propagated color
/// toward neutral for pixels whose channels are all gone.
pub fn reconstruct(
    img: &mut RgbImage,
    mask: &[u8],
    clip_bal: [f32; 3],
    neutral_pull: f32,
) {
    let (w, h) = (img.width, img.height);
    // Level 0 of the prior: unclipped pixels, at quarter resolution to
    // bound memory (the prior is low-frequency by nature).
    let (pw, ph) = (w.div_ceil(4), h.div_ceil(4));
    let mut levels: Vec<Vec<[f32; 4]>> = Vec::new();
    {
        let mut l0 = vec![[0f32; 4]; pw * ph];
        l0.par_chunks_mut(pw).enumerate().for_each(|(by, row)| {
            for (bx, acc) in row.iter_mut().enumerate() {
                for sy in 0..4usize {
                    for sx in 0..4usize {
                        let (x, y) = (bx * 4 + sx, by * 4 + sy);
                        if x >= w || y >= h {
                            continue;
                        }
                        if mask[y * w + x] != 0 {
                            continue;
                        }
                        let p = img.data[y * w + x];
                        // Stay away from the clip shoulder.
                        if p[0] > 0.9 * clip_bal[0]
                            || p[1] > 0.9 * clip_bal[1]
                            || p[2] > 0.9 * clip_bal[2]
                        {
                            continue;
                        }
                        let lum = (p[0] + p[1] + p[2]).max(1e-6);
                        // Weight bright pixels more: the prior should carry
                        // the color of the area feeding the highlight.
                        let wgt = lum;
                        acc[0] += p[0] * wgt;
                        acc[1] += p[1] * wgt;
                        acc[2] += p[2] * wgt;
                        acc[3] += wgt;
                    }
                }
            }
        });
        levels.push(l0);
    }
    // Downsample the weighted sums all the way to one global cell, so a
    // frame whose whole region is clipped still inherits the photo's
    // overall color rather than neutral.
    let (mut cw, mut ch) = (pw, ph);
    while cw > 1 || ch > 1 {
        let (nw, nh) = (cw.div_ceil(2), ch.div_ceil(2));
        let prev = levels.last().unwrap();
        let mut next = vec![[0f32; 4]; nw * nh];
        for y in 0..ch {
            for x in 0..cw {
                let s = prev[y * cw + x];
                let d = &mut next[(y / 2) * nw + x / 2];
                for k in 0..4 {
                    d[k] += s[k];
                }
            }
        }
        levels.push(next);
        cw = nw;
        ch = nh;
    }
    // Resolve each level to a dense color field, coarse to fine: cells
    // with weight take their own mean, empty cells inherit the parent.
    let mut dims = Vec::new();
    {
        let (mut dw, mut dh) = (pw, ph);
        for _ in 0..levels.len() {
            dims.push((dw, dh));
            dw = dw.div_ceil(2);
            dh = dh.div_ceil(2);
        }
    }
    let mut dense: Vec<Vec<[f32; 3]>> = vec![Vec::new(); levels.len()];
    for li in (0..levels.len()).rev() {
        let (dw, dh) = dims[li];
        let mut field = vec![[0f32; 3]; dw * dh];
        for y in 0..dh {
            for x in 0..dw {
                let cell = levels[li][y * dw + x];
                field[y * dw + x] = if cell[3] > 1e-6 {
                    [cell[0] / cell[3], cell[1] / cell[3], cell[2] / cell[3]]
                } else if li + 1 < levels.len() {
                    let (uw, _) = dims[li + 1];
                    dense[li + 1][(y / 2) * uw + x / 2]
                } else {
                    // Nothing unclipped anywhere: neutral mid gray.
                    [0.5, 0.5, 0.5]
                };
            }
        }
        dense[li] = field;
    }
    let prior = &dense[0];
    let (dw, dh) = dims[0];
    let prior_at = |x: usize, y: usize| -> [f32; 3] {
        // Bilinear over the quarter-res prior.
        let fx = (x as f32 / 4.0 - 0.5).max(0.0);
        let fy = (y as f32 / 4.0 - 0.5).max(0.0);
        let (x0, y0) = (fx as usize, fy as usize);
        let (x1, y1) = ((x0 + 1).min(dw - 1), (y0 + 1).min(dh - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let mut out = [0f32; 3];
        for c in 0..3 {
            let a = prior[y0 * dw + x0][c] * (1.0 - tx) + prior[y0 * dw + x1][c] * tx;
            let b = prior[y1 * dw + x0][c] * (1.0 - tx) + prior[y1 * dw + x1][c] * tx;
            out[c] = a * (1.0 - ty) + b * ty;
        }
        out
    };

    img.data
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, px) in row.iter_mut().enumerate() {
                let bits = mask[y * w + x];
                if bits == 0 {
                    continue;
                }
                let p = prior_at(x, y);
                let clipped: Vec<usize> = (0..3).filter(|c| bits & (1 << c) != 0).collect();
                let free: Vec<usize> = (0..3).filter(|c| bits & (1 << c) == 0).collect();
                if free.is_empty() {
                    // Everything gone: the prior's color at the clip
                    // luminance, pulled toward neutral.
                    let scale = (0..3)
                        .map(|c| clip_bal[c] / p[c].max(1e-6))
                        .fold(f32::MIN, f32::max);
                    let lum = (clip_bal[0] + clip_bal[1] + clip_bal[2]) / 3.0;
                    for c in 0..3 {
                        let tinted = p[c] * scale;
                        let neutral = lum * scale * p.iter().sum::<f32>() / 3.0
                            / ((p[0] + p[1] + p[2]) / 3.0).max(1e-6);
                        let v = tinted + neutral_pull * (neutral - tinted);
                        px[c] = px[c].max(v);
                    }
                } else {
                    // Scale the prior through the surviving channels.
                    let mut scale = 0.0;
                    for &c in &free {
                        scale += px[c] / p[c].max(1e-6);
                    }
                    scale /= free.len() as f32;
                    for &c in &clipped {
                        px[c] = px[c].max(p[c] * scale);
                    }
                }
            }
        });
}

/// Convenience: mask, then reconstruct on the balanced image.
pub fn run(raw: &RawImage, img: &mut RgbImage, neutral_pull: f32) {
    let mask = clip_mask(raw);
    reconstruct(img, &mask, raw.clip_balanced(), neutral_pull);
}

/// The share of pixels with any clipped channel, for reports.
pub fn clipped_share(raw: &RawImage) -> f64 {
    let m: Mosaic = raw.mosaic_view();
    let mut clipped = 0u64;
    let [l, t, w, h] = raw.visible;
    for y in t..t + h {
        for x in l..l + w {
            let c = raw.cfa.channel4(x, y);
            if m.get(x, y) >= raw.clip[c] * 0.995 {
                clipped += 1;
            }
        }
    }
    clipped as f64 / (w * h) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A warm gradient with the red channel clipped in the middle is
    /// rebuilt warm, not gray: the ratio comes back from the surround.
    #[test]
    fn rebuilds_a_clipped_channel_from_surrounding_color() {
        let (w, h) = (128, 64);
        let mut img = RgbImage::new(w, h);
        let mut mask = vec![0u8; w * h];
        // True scene: R = 1.6×G, B = 0.5×G, G ramps over x.
        for y in 0..h {
            for x in 0..w {
                let g = 0.2 + 1.2 * (x as f32 / w as f32);
                let (r, b) = (1.6 * g, 0.5 * g);
                let i = y * w + x;
                if r >= 1.0 {
                    img.data[i] = [1.0, g, b]; // clipped red
                    mask[i] = 1;
                } else {
                    img.data[i] = [r, g, b];
                }
            }
        }
        reconstruct(&mut img, &mask, [1.0, 1.0, 1.0], 0.3);
        // Deep inside the clipped zone red follows the ratio again.
        let p = img.at(w - 8, h / 2);
        let ratio = p[0] / p[1];
        assert!(
            (ratio - 1.6).abs() < 0.25,
            "rebuilt R/G {ratio}, wanted about 1.6"
        );
        assert!(p[0] > 1.5, "red should rise above clip, got {}", p[0]);
        // Unclipped pixels untouched.
        let q = img.at(4, 10);
        assert!((q[0] - 1.6 * q[1]).abs() < 1e-5);
    }
}
