//! Image quality metrics over interleaved RGB f32 buffers: PSNR, ΔE2000
//! statistics, false color in fine detail, zipper energy and slanted-edge
//! MTF50.

use crate::de::ciede2000;
use crate::mat3::{Mat3, Vec3, mul_vec};
use crate::space;

/// An interleaved RGB f32 image borrowed for scoring.
#[derive(Clone, Copy)]
pub struct Rgb<'a> {
    pub data: &'a [f32],
    pub width: usize,
    pub height: usize,
}

impl<'a> Rgb<'a> {
    pub fn new(data: &'a [f32], width: usize, height: usize) -> Self {
        assert_eq!(data.len(), width * height * 3);
        Self { data, width, height }
    }
    #[inline]
    pub fn px(&self, x: usize, y: usize) -> [f32; 3] {
        let i = (y * self.width + x) * 3;
        [self.data[i], self.data[i + 1], self.data[i + 2]]
    }
}

/// Peak signal-to-noise ratio in dB over all channels, with `peak` the
/// reference's nominal full scale.
pub fn psnr(a: Rgb, b: Rgb, peak: f64) -> f64 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let mse: f64 = a
        .data
        .iter()
        .zip(b.data)
        .map(|(x, y)| {
            let d = (*x - *y) as f64;
            d * d
        })
        .sum::<f64>()
        / a.data.len() as f64;
    10.0 * (peak * peak / mse.max(1e-20)).log10()
}

/// ΔE2000 summary between two camera-space images rendered through the
/// same camera→XYZ(D65) matrix: mean, median, 95th percentile and maximum.
pub struct DeStats {
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

pub fn de_stats(a: Rgb, b: Rgb, cam_to_xyz: &Mat3, border: usize) -> DeStats {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let mut des = Vec::with_capacity((a.width - 2 * border) * (a.height - 2 * border));
    for y in border..a.height - border {
        for x in border..a.width - border {
            let lab = |img: &Rgb| {
                let p = img.px(x, y);
                let xyz = mul_vec(cam_to_xyz, &[p[0] as f64, p[1] as f64, p[2] as f64]);
                space::xyz_to_lab(&xyz, &space::WP_D65)
            };
            des.push(ciede2000(&lab(&a), &lab(&b)));
        }
    }
    des.sort_by(f64::total_cmp);
    let n = des.len();
    DeStats {
        mean: des.iter().sum::<f64>() / n as f64,
        p50: des[n / 2],
        p95: des[(n as f64 * 0.95) as usize],
        max: des[n - 1],
    }
}

/// Luma of a camera pixel for detector purposes (plain mean).
#[inline]
fn luma(p: [f32; 3]) -> f32 {
    (p[0] + p[1] + p[2]) / 3.0
}

/// False-color score: mean absolute chroma error (against the reference)
/// over the pixels whose reference holds fine detail, where demosaics
/// invent color. Chroma is (R−G, B−G) normalized by local luma. Returns
/// (score, share of pixels in the mask).
pub fn false_color(reference: Rgb, test: Rgb, border: usize) -> (f64, f64) {
    assert_eq!((reference.width, reference.height), (test.width, test.height));
    let (w, h) = (reference.width, reference.height);
    let mut sum = 0.0;
    let mut count = 0usize;
    let mut masked = 0usize;
    for y in border.max(2)..h - border.max(2) {
        for x in border.max(2)..w - border.max(2) {
            // Fine detail: high-pass energy of the reference luma over a
            // 3×3 against its 5×5 surroundings.
            let mut m3 = 0.0;
            let mut m5 = 0.0;
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let v = luma(reference.px((x as i32 + dx) as usize, (y as i32 + dy) as usize));
                    m5 += v;
                    if dx.abs() <= 1 && dy.abs() <= 1 {
                        m3 += v;
                    }
                }
            }
            m5 /= 25.0;
            m3 /= 9.0;
            let c = luma(reference.px(x, y));
            let hf = (c - m3).abs() + (m3 - m5).abs();
            count += 1;
            if hf < 0.03 * (m5.abs() + 0.02) {
                continue;
            }
            masked += 1;
            let r = reference.px(x, y);
            let t = test.px(x, y);
            let l = (luma(r) + 0.02).max(1e-4);
            let dc = ((t[0] - t[1]) - (r[0] - r[1])).abs() + ((t[2] - t[1]) - (r[2] - r[1])).abs();
            sum += (dc / l) as f64;
        }
    }
    (
        if masked == 0 { 0.0 } else { sum / masked as f64 },
        masked as f64 / count.max(1) as f64,
    )
}

/// Zipper score: the test image's extra alternating energy along rows and
/// columns relative to the reference (second difference of luma), mean
/// absolute, normalized by local level.
pub fn zipper(reference: Rgb, test: Rgb, border: usize) -> f64 {
    let (w, h) = (reference.width, reference.height);
    let mut sum = 0.0;
    let mut n = 0usize;
    let b = border.max(1);
    for y in b..h - b {
        for x in b..w - b {
            let d2 = |img: &Rgb| {
                let c = luma(img.px(x, y));
                let hx = luma(img.px(x - 1, y)) + luma(img.px(x + 1, y)) - 2.0 * c;
                let vx = luma(img.px(x, y - 1)) + luma(img.px(x, y + 1)) - 2.0 * c;
                (hx.abs() + vx.abs(), c)
            };
            let (dr, lr) = d2(&reference);
            let (dt, _) = d2(&test);
            sum += (((dt - dr).max(0.0)) / (lr.abs() + 0.02)) as f64;
            n += 1;
        }
    }
    sum / n.max(1) as f64
}

/// MTF50 of a near-vertical slanted edge in `img` (green channel), in
/// cycles per pixel: the ISO 12233 e-SFR idea reduced to its core. The
/// edge must cross the full height of the region.
pub fn mtf50_slanted_edge(img: Rgb) -> Option<f64> {
    let (w, h) = (img.width, img.height);
    // Edge position per row: the centroid of the gradient.
    let mut xs = Vec::with_capacity(h);
    for y in 0..h {
        let mut num = 0.0f64;
        let mut den = 0.0f64;
        for x in 1..w {
            let g = (img.px(x, y)[1] - img.px(x - 1, y)[1]).abs() as f64;
            num += g * (x as f64 - 0.5);
            den += g;
        }
        if den <= 1e-9 {
            return None;
        }
        xs.push(num / den);
    }
    // Fit x = a + b·y.
    let n = h as f64;
    let sy: f64 = (0..h).map(|y| y as f64).sum();
    let sx: f64 = xs.iter().sum();
    let syy: f64 = (0..h).map(|y| (y * y) as f64).sum();
    let sxy: f64 = xs.iter().enumerate().map(|(y, x)| y as f64 * x).sum();
    let b = (n * sxy - sy * sx) / (n * syy - sy * sy);
    let a = (sx - b * sy) / n;
    // Oversampled ESF by distance from the fitted edge.
    const OS: usize = 4;
    let half = 16i32;
    let bins = (2 * half as usize) * OS;
    let mut esf = vec![0.0f64; bins];
    let mut cnt = vec![0.0f64; bins];
    for y in 0..h {
        let edge = a + b * y as f64;
        for x in 0..w {
            let d = x as f64 - edge;
            if d.abs() >= half as f64 {
                continue;
            }
            let bin = ((d + half as f64) * OS as f64) as usize;
            if bin < bins {
                esf[bin] += img.px(x, y)[1] as f64;
                cnt[bin] += 1.0;
            }
        }
    }
    for i in 0..bins {
        if cnt[i] > 0.0 {
            esf[i] /= cnt[i];
        }
    }
    // Fill gaps from neighbors.
    for i in 1..bins {
        if cnt[i] == 0.0 {
            esf[i] = esf[i - 1];
        }
    }
    // LSF, Hann window, DFT magnitude.
    let mut lsf: Vec<f64> = (1..bins).map(|i| esf[i] - esf[i - 1]).collect();
    let m = lsf.len();
    for (i, v) in lsf.iter_mut().enumerate() {
        let wnd = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (m - 1) as f64).cos();
        *v *= wnd;
    }
    let mag = |f: f64| -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, v) in lsf.iter().enumerate() {
            let ph = -2.0 * std::f64::consts::PI * f * i as f64 / OS as f64;
            re += v * ph.cos();
            im += v * ph.sin();
        }
        (re * re + im * im).sqrt()
    };
    let m0 = mag(0.0);
    if m0 <= 1e-9 {
        return None;
    }
    let mut prev = 1.0;
    let steps = 200;
    for s in 1..=steps {
        let f = s as f64 / steps as f64; // cycles per pixel, up to 1.0
        let v = mag(f) / m0;
        if v < 0.5 {
            let f_prev = (s - 1) as f64 / steps as f64;
            let t = (0.5 - prev) / (v - prev);
            return Some(f_prev + t * (f - f_prev));
        }
        prev = v;
    }
    Some(1.0)
}

/// Renders a camera-space pixel to 8-bit sRGB through a matrix, for crops.
pub fn to_srgb8(px: [f32; 3], cam_to_srgb: &Mat3, exposure: f64) -> [u8; 3] {
    let v: Vec3 = [px[0] as f64, px[1] as f64, px[2] as f64];
    let rgb = mul_vec(cam_to_srgb, &v);
    let mut out = [0u8; 3];
    for c in 0..3 {
        out[c] = (space::srgb_encode((rgb[c] * exposure).clamp(0.0, 1.0)) * 255.0 + 0.5) as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psnr_of_identical_is_huge_and_of_offset_is_known() {
        let a: Vec<f32> = (0..48).map(|i| i as f32 / 48.0).collect();
        let mut b = a.clone();
        assert!(psnr(Rgb::new(&a, 4, 4), Rgb::new(&b, 4, 4), 1.0) > 100.0);
        for v in &mut b {
            *v += 0.1;
        }
        let got = psnr(Rgb::new(&a, 4, 4), Rgb::new(&b, 4, 4), 1.0);
        assert!((got - 20.0).abs() < 1e-6, "{got}");
    }

    #[test]
    fn mtf50_of_an_ideal_edge_is_high_and_of_a_blurred_edge_lower() {
        let (w, h) = (64, 64);
        let edge = |blur: f64| {
            let mut data = vec![0.0f32; w * h * 3];
            for y in 0..h {
                for x in 0..w {
                    let e = 30.0 + 0.1 * y as f64;
                    let d = x as f64 - e;
                    let v = if blur <= 0.0 {
                        if d < 0.0 { 0.1 } else { 0.9 }
                    } else {
                        0.1 + 0.8 / (1.0 + (-d / blur).exp())
                    };
                    for c in 0..3 {
                        data[(y * w + x) * 3 + c] = v as f32;
                    }
                }
            }
            data
        };
        let sharp = edge(0.0);
        let soft = edge(1.5);
        let m_sharp = mtf50_slanted_edge(Rgb::new(&sharp, w, h)).unwrap();
        let m_soft = mtf50_slanted_edge(Rgb::new(&soft, w, h)).unwrap();
        assert!(m_sharp > 0.35, "sharp {m_sharp}");
        assert!(m_soft < m_sharp * 0.75, "soft {m_soft} sharp {m_sharp}");
    }

    #[test]
    fn false_color_flags_invented_chroma_on_detail() {
        let (w, h) = (32, 32);
        let mut reference = vec![0.0f32; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                // Fine vertical stripes, neutral.
                let v = if x % 2 == 0 { 0.2 } else { 0.8 };
                for c in 0..3 {
                    reference[(y * w + x) * 3 + c] = v;
                }
            }
        }
        let mut tinted = reference.clone();
        for i in (0..tinted.len()).step_by(3) {
            tinted[i] += 0.1; // red cast
        }
        let (clean, share) = false_color(
            Rgb::new(&reference, w, h),
            Rgb::new(&reference, w, h),
            2,
        );
        let (bad, _) = false_color(Rgb::new(&reference, w, h), Rgb::new(&tinted, w, h), 2);
        assert!(share > 0.5);
        assert!(clean < 1e-9);
        assert!(bad > 0.1);
    }
}
