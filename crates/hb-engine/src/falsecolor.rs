//! False-color suppression: on a sensor without an anti-aliasing filter,
//! fine repeating detail near Nyquist leaves every demosaic with invented
//! chroma. A detector finds those pixels from the green plane's
//! high-frequency energy and pulls their chroma toward the local median;
//! luminance is never touched, and smooth areas pass through unchanged.

use crate::RgbImage;
use crate::noise::NoiseModel;
use rayon::prelude::*;

/// Suppresses false color in place. `strength` 0 disables, 1 is the tuned
/// default; the noise model keeps the detector from firing on grain alone.
pub fn suppress(img: &mut RgbImage, noise: &NoiseModel, strength: f32) {
    if strength <= 0.0 {
        return;
    }
    let (w, h) = (img.width, img.height);
    // Detector from the green plane: 3×3 high-pass energy against the 7×7
    // local level.
    let green: Vec<f32> = img.data.iter().map(|p| p[1]).collect();
    let g_at = |x: isize, y: isize| green[crate::mirror(y, h) * w + crate::mirror(x, w)];
    let mut t = vec![0f32; w * h];
    t.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let yi = y as isize;
        for (x, o) in row.iter_mut().enumerate() {
            let xi = x as isize;
            let c = g_at(xi, yi);
            let mut m3 = 0.0;
            for dy in -1isize..=1 {
                for dx in -1isize..=1 {
                    m3 += g_at(xi + dx, yi + dy);
                }
            }
            m3 /= 9.0;
            let mut m7 = 0.0;
            for dy in (-3isize..=3).step_by(2) {
                for dx in (-3isize..=3).step_by(2) {
                    m7 += g_at(xi + dx, yi + dy);
                }
            }
            m7 /= 16.0;
            // Alternating energy: the pixel against its 3×3, and the 3×3
            // against the wider surround.
            let hf = (c - m3).abs() + 0.5 * (m3 - m7).abs();
            let sigma = noise.sigma(1, m7.max(0.0)) as f32;
            let level = m7.abs() + 0.01;
            // Start where detail exceeds both a contrast share and the
            // noise floor; saturate one octave higher.
            let t0 = (0.05 * level).max(3.0 * sigma);
            *o = (((hf - t0) / t0).clamp(0.0, 1.0)) * strength.min(1.0);
        }
    });
    // Blur the detector a touch so suppression has no hard seams.
    let t_at = |x: isize, y: isize, buf: &[f32]| buf[crate::mirror(y, h) * w + crate::mirror(x, w)];
    let mut t2 = vec![0f32; w * h];
    t2.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let yi = y as isize;
        for (x, o) in row.iter_mut().enumerate() {
            let xi = x as isize;
            let mut s = 0.0;
            for dy in -1isize..=1 {
                for dx in -1isize..=1 {
                    s += t_at(xi + dx, yi + dy, &t);
                }
            }
            *o = s / 9.0;
        }
    });

    // Three iterations of chroma averaging where the detector fires. A
    // box mean (not a median) is what cancels chroma that alternates at
    // the pixel rate, the signature of Nyquist false color; luminance is
    // untouched, so detail survives.
    for _ in 0..3 {
        let snapshot = img.data.clone();
        let px_at = |x: isize, y: isize| -> [f32; 3] {
            snapshot[crate::mirror(y, h) * w + crate::mirror(x, w)]
        };
        img.data
            .par_chunks_mut(w)
            .enumerate()
            .for_each(|(y, row)| {
                let yi = y as isize;
                for (x, px) in row.iter_mut().enumerate() {
                    let k = t2[y * w + x];
                    if k <= 1e-3 {
                        continue;
                    }
                    let xi = x as isize;
                    let (mut cr, mut cb) = (0f32, 0f32);
                    for dy in -1isize..=1 {
                        for dx in -1isize..=1 {
                            let p = px_at(xi + dx, yi + dy);
                            cr += p[0] - p[1];
                            cb += p[2] - p[1];
                        }
                    }
                    let g = px[1];
                    let r2 = g + cr / 9.0;
                    let b2 = g + cb / 9.0;
                    px[0] += k * (r2 - px[0]);
                    px[2] += k * (b2 - px[2]);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Invented chroma on a fine neutral grating is removed; a smooth
    /// colored area is untouched.
    #[test]
    fn cleans_gratings_and_spares_smooth_color() {
        let (w, h) = (48, 48);
        let mut img = RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                if y < 24 {
                    // Fine neutral stripes with alternating red/blue error.
                    let v = if x % 2 == 0 { 0.2 } else { 0.8 };
                    let e = if x % 2 == 0 { 0.08 } else { -0.08 };
                    img.data[y * w + x] = [v + e, v, v - e];
                } else {
                    // Smooth saturated area.
                    img.data[y * w + x] = [0.6, 0.3, 0.2];
                }
            }
        }
        let before_smooth = img.at(24, 36);
        suppress(&mut img, &NoiseModel::default(), 1.0);
        // Grating chroma shrank hard.
        let mut chroma = 0.0;
        for y in 4..20 {
            for x in 4..44 {
                let p = img.at(x, y);
                chroma += (p[0] - p[1]).abs() + (p[2] - p[1]).abs();
            }
        }
        chroma /= 16.0 * 40.0;
        assert!(chroma < 0.03, "left {chroma}");
        // Smooth color identical.
        let after = img.at(24, 36);
        for c in 0..3 {
            assert!((after[c] - before_smooth[c]).abs() < 1e-6);
        }
    }
}
