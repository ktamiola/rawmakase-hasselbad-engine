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

/// Prior cells are this many pixels wide: the prior is low-frequency by
/// nature, and a small grid bounds memory.
const CELL: usize = 4;

/// The color (channels summing to 1) highlights take where their own is
/// lost: a smooth field, dense over the frame.
struct Prior {
    width: usize,
    height: usize,
    color: Vec<[f32; 3]>,
}

/// Bilinear sample of a cell grid at `(x, y)` in units of its cells, with
/// cell centers at halves.
#[inline]
fn sample(grid: &[[f32; 3]], w: usize, h: usize, x: f32, y: f32) -> [f32; 3] {
    let fx = (x - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (y - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (fx as usize, fy as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let (a, b) = (grid[y0 * w + x0], grid[y0 * w + x1]);
    let (c, d) = (grid[y1 * w + x0], grid[y1 * w + x1]);
    std::array::from_fn(|k| {
        let top = a[k] + (b[k] - a[k]) * tx;
        let bottom = c[k] + (d[k] - c[k]) * tx;
        top + (bottom - top) * ty
    })
}

impl Prior {
    /// Pull–push interpolation of the unclipped colors. Every step between
    /// levels is a tent filter and every cell blends its own color with the
    /// coarser level's by how much it knows, so the pyramid's cells never
    /// show as edges. `source` gives a pixel's color and its confidence
    /// (0–1), none where it has nothing to say.
    fn new(
        (w, h): (usize, usize),
        source: impl Fn(usize, usize) -> Option<([f32; 3], f32)> + Sync,
    ) -> Prior {
        let (pw, ph) = (w.div_ceil(CELL), h.div_ceil(CELL));
        // Color × confidence, and the confidence (0–1).
        let mut base = vec![[0f32; 4]; pw * ph];
        base.par_chunks_mut(pw).enumerate().for_each(|(by, row)| {
            for (bx, acc) in row.iter_mut().enumerate() {
                for y in by * CELL..((by + 1) * CELL).min(h) {
                    for x in bx * CELL..((bx + 1) * CELL).min(w) {
                        let Some((p, confidence)) = source(x, y) else {
                            continue;
                        };
                        let p = p.map(|v| v.max(0.0));
                        let sum = p[0] + p[1] + p[2];
                        if sum <= 1e-6 {
                            continue;
                        }
                        let weight = confidence / (CELL * CELL) as f32;
                        for c in 0..3 {
                            acc[c] += p[c] / sum * weight;
                        }
                        acc[3] += weight;
                    }
                }
            }
        });

        let mut levels = vec![(pw, ph, base)];
        while let Some((cw, ch, fine)) = levels.last().filter(|l| l.0 > 1 || l.1 > 1) {
            let (cw, ch) = (*cw, *ch);
            let (nw, nh) = (cw.div_ceil(2), ch.div_ceil(2));
            let mut next = vec![[0f32; 4]; nw * nh];
            next.par_chunks_mut(nw).enumerate().for_each(|(y, row)| {
                const TENT: [f32; 4] = [0.25, 0.75, 0.75, 0.25];
                for (x, out) in row.iter_mut().enumerate() {
                    for (j, ky) in TENT.iter().enumerate() {
                        for (i, kx) in TENT.iter().enumerate() {
                            // Cells 2x−1 to 2x+2 lie under this one's tent.
                            let (sx, sy) = (2 * x + i, 2 * y + j);
                            if sx < 1 || sy < 1 || sx > cw || sy > ch {
                                continue;
                            }
                            let s = fine[(sy - 1) * cw + sx - 1];
                            for k in 0..4 {
                                out[k] += s[k] * kx * ky;
                            }
                        }
                    }
                    // A cell can't know its color better than fully.
                    let over = out[3].max(1.0);
                    *out = out.map(|v| v / over);
                }
            });
            levels.push((nw, nh, next));
        }

        // Coarse to fine. The one cell at the top takes whatever color the
        // frame has, or neutral when nothing in it is unclipped.
        let (_, _, top) = levels.pop().expect("the base level");
        let [r, g, b, known] = top[0];
        let mut color = vec![if known > 0.0 {
            [r / known, g / known, b / known]
        } else {
            [1.0 / 3.0; 3]
        }];
        let (mut width, mut height) = (1, 1);
        while let Some((cw, ch, own)) = levels.pop() {
            let mut finer = vec![[0f32; 3]; cw * ch];
            finer.par_chunks_mut(cw).enumerate().for_each(|(y, row)| {
                for (x, out) in row.iter_mut().enumerate() {
                    let at = (x as f32 + 0.5) / 2.0;
                    let up = sample(&color, width, height, at, (y as f32 + 0.5) / 2.0);
                    let o = own[y * cw + x];
                    *out = std::array::from_fn(|c| o[c] + (1.0 - o[3]) * up[c]);
                }
            });
            (color, width, height) = (finer, cw, ch);
        }
        Prior { width, height, color }
    }

    /// The color at pixel `(x, y)`.
    #[inline]
    fn at(&self, x: usize, y: usize) -> [f32; 3] {
        let cell = |v: usize| (v as f32 + 0.5) / CELL as f32;
        sample(&self.color, self.width, self.height, cell(x), cell(y))
    }
}

/// Reconstructs clipped highlights of the white-balanced image in place.
/// `clip_bal` is the white-balanced clip level per channel; `mask` comes
/// from [`clip_mask`]. `neutral_pull` (0–1) blends the propagated color
/// toward neutral for pixels with fewer than two channels left.
pub fn reconstruct(img: &mut RgbImage, mask: &[u8], clip_bal: [f32; 3], neutral_pull: f32) {
    if mask.iter().all(|bits| *bits == 0) {
        return;
    }
    let (w, h) = (img.width, img.height);
    // The clipped area continues its bright surround, not the dark land or
    // deep sky that happens to touch it; and a channel about to clip says
    // little about color.
    let confidence = |p: [f32; 3], bits: u8| {
        let near = (0..3).map(|c| p[c] / clip_bal[c]).fold(0.0, f32::max);
        let least = (0..3)
            .filter(|c| bits & (1 << c) == 0)
            .map(|c| trust(p[c], clip_bal[c]))
            .fold(1.0, f32::min);
        near.min(1.0).powi(4) * least
    };
    // First from the unclipped pixels alone. Where one channel clipped, the
    // other two settle it well, and these pixels ring the ones that lost
    // more: rebuilt, they lead the second prior, which every pixel uses.
    let data = &img.data;
    let first = Prior::new((w, h), |x, y| {
        let i = y * w + x;
        (mask[i] == 0).then(|| (data[i], confidence(data[i], 0)))
    });
    let prior = Prior::new((w, h), |x, y| {
        let i = y * w + x;
        let (p, bits) = (data[i], mask[i]);
        match bits.count_ones() {
            0 => Some((p, confidence(p, 0))),
            1 => {
                let known = confidence(p, bits);
                (known > 0.0)
                    .then(|| (rebuild(p, bits, first.at(x, y), clip_bal, neutral_pull), known))
            }
            _ => None,
        }
    });
    img.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let bits = mask[y * w + x];
            if bits != 0 {
                *px = rebuild(*px, bits, prior.at(x, y), clip_bal, neutral_pull);
            }
        }
    });
}

/// How far a channel's value can be trusted: fully up to 90 % of its clip,
/// then less and less, so nothing jumps where it clips.
#[inline]
fn trust(value: f32, clip: f32) -> f32 {
    let t = ((1.0 - value / clip) / 0.1).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// One pixel: the prior's color, scaled to the channels that survived.
#[inline]
fn rebuild(
    px: [f32; 3],
    bits: u8,
    prior: [f32; 3],
    clip_bal: [f32; 3],
    neutral_pull: f32,
) -> [f32; 3] {
    let clipped = |c: usize| bits & (1 << c) != 0;
    let trust: [f32; 3] = std::array::from_fn(|c| {
        if clipped(c) { 0.0 } else { trust(px[c], clip_bal[c]).max(1e-4) }
    });
    // It takes two channels to tell a color; with fewer, more neutral. The
    // second best of three is the largest of the pairs' lesser.
    let [r, g, b] = trust;
    let known = r.min(g).max(g.min(b)).max(r.min(b));
    let pull = neutral_pull * (1.0 - known);
    let color = prior.map(|v| (v + pull * (1.0 / 3.0 - v)).max(1e-4));
    let total: f32 = trust.iter().sum();
    let scale = if total > 0.0 {
        // The geometric mean: red and blue surviving on either side of a
        // clipped green settle it even where the prior is too warm or cold.
        let log: f32 = (0..3)
            .map(|c| trust[c] * (px[c].max(1e-6) / color[c]).ln())
            .sum();
        (log / total).exp()
    } else {
        // Everything gone: as bright as the last channel to clip.
        (0..3).map(|c| clip_bal[c] / color[c]).fold(0.0, f32::max)
    };
    // A clipped channel was at least at its clip.
    std::array::from_fn(|c| if clipped(c) { px[c].max(color[c] * scale) } else { px[c] })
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
        // Green peaks at 1.39 and doesn't clip.
        reconstruct(&mut img, &mask, [1.0, 1.6, 1.6], 0.3);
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

    /// Daylight clip levels: green goes first, red last.
    const CLIP: [f32; 3] = [2.8, 1.04, 1.38];

    /// Clips a scene at [`CLIP`]; returns the image and its mask.
    fn clip_scene(
        w: usize,
        h: usize,
        scene: impl Fn(usize, usize) -> [f32; 3],
    ) -> (RgbImage, Vec<u8>) {
        let mut img = RgbImage::new(w, h);
        let mut mask = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let p = scene(x, y);
                for c in 0..3 {
                    img.data[y * w + x][c] = p[c].min(CLIP[c]);
                    mask[y * w + x] |= ((p[c] >= CLIP[c]) as u8) << c;
                }
            }
        }
        (img, mask)
    }

    /// An overcast sky whose clipped part runs right up to a dark purplish
    /// ridge, with its unclipped part far off: it comes back near white, and
    /// without the edges of the prior's cells (rectangles of 4·2ⁿ pixels).
    #[test]
    fn a_clipped_cloud_stays_white_and_seamless() {
        let (w, h) = (1100, 900);
        let (mut img, mask) = clip_scene(w, h, |x, y| {
            let ridge = 500.0 + 120.0 * (x as f32 / 90.0).sin();
            if y as f32 > ridge {
                [0.12, 0.06, 0.09]
            } else {
                [1.6 - 0.9 * x as f32 / w as f32; 3]
            }
        });
        reconstruct(&mut img, &mask, CLIP, 0.35);

        let green = |x: usize, y: usize| {
            let p = img.at(x, y);
            2.0 * p[1] / (p[0] + p[2])
        };
        for y in 1..h {
            for x in 1..w {
                if mask[y * w + x] == 0 {
                    continue;
                }
                let g = green(x, y);
                assert!((g - 1.0).abs() < 0.08, "tint {g} at ({x}, {y})");
                for (nx, ny) in [(x - 1, y), (x, y - 1)] {
                    if mask[ny * w + nx] == mask[y * w + x] {
                        let step = (g - green(nx, ny)).abs();
                        assert!(step < 0.01, "a seam of {step} at ({x}, {y})");
                    }
                }
            }
        }
    }

    /// With every channel gone the area is about as bright as the last
    /// channel's clip, however dark the colors around it are.
    #[test]
    fn a_blown_area_does_not_outshine_its_clip() {
        let (mut img, mask) = clip_scene(256, 256, |x, _| {
            if x < 128 { [0.05, 0.04, 0.03] } else { [4.0; 3] }
        });
        reconstruct(&mut img, &mask, CLIP, 0.35);
        let p = img.at(200, 128);
        for c in 0..3 {
            assert!(p[c] >= CLIP[c] && p[c] < 1.5 * CLIP[0], "{p:?}");
        }
    }

    /// Nothing unclipped in the whole frame: white, not magenta.
    #[test]
    fn a_fully_blown_frame_is_neutral() {
        let (mut img, mask) = clip_scene(40, 24, |_, _| [4.0; 3]);
        reconstruct(&mut img, &mask, CLIP, 0.35);
        let p = img.at(20, 12);
        assert!(p.iter().all(|v| (v - CLIP[0]).abs() < 1e-3), "{p:?}");
    }
}
