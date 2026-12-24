//! Per-lens shading correction: a radial gain per channel, fitted from a
//! flat-field shot. This is what removes both vignetting and the magenta
//! edge cast wide X1D lenses leave (a per-channel difference no single
//! camera profile can carry), applied to the mosaic before demosaicing.

use crate::raw::RawImage;
use rayon::prelude::*;

/// A fitted shading map: per channel (r, g, b), gain(r²) as a polynomial
/// `k0 + k1·r² + k2·r⁴ + k3·r⁶` over the radius normalized to the visible
/// diagonal. Correction divides by the polynomial normalized at center.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shading {
    pub coeffs: [[f64; 4]; 3],
}

impl Shading {
    /// The channel's gain at normalized radius² `r2`, relative to center.
    #[inline]
    pub fn gain(&self, c: usize, r2: f64) -> f64 {
        let k = &self.coeffs[c];
        let f = k[0] + k[1] * r2 + k[2] * r2 * r2 + k[3] * r2 * r2 * r2;
        (f / k[0]).max(1e-3)
    }

    /// Serializes to the simple JSON the CLI stores.
    pub fn to_json(&self) -> String {
        let rows: Vec<String> = self
            .coeffs
            .iter()
            .map(|k| format!("[{}, {}, {}, {}]", k[0], k[1], k[2], k[3]))
            .collect();
        format!("{{\"shading\": [{}]}}\n", rows.join(", "))
    }

    /// Reads [`Shading::to_json`]'s format (tolerant of whitespace).
    pub fn from_json(s: &str) -> Option<Shading> {
        let nums: Vec<f64> = s
            .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == 'e' || c == 'E'))
            .filter(|t| !t.is_empty())
            .filter_map(|t| t.parse().ok())
            .collect();
        if nums.len() != 12 {
            return None;
        }
        let mut coeffs = [[0.0; 4]; 3];
        for c in 0..3 {
            for k in 0..4 {
                coeffs[c][k] = nums[c * 4 + k];
            }
        }
        Some(Shading { coeffs })
    }
}

/// Fits a shading map from a flat-field RAW (an evenly lit, defocused
/// white surface). Samples are binned by radius per channel; each bin's
/// median defeats dust and noise; weighted least squares fits the radial
/// polynomial.
pub fn fit_flat(raw: &RawImage) -> Option<Shading> {
    let [l, t, w, h] = raw.visible;
    let (cx, cy) = (l as f64 + w as f64 / 2.0, t as f64 + h as f64 / 2.0);
    let r_norm = ((w * w + h * h) as f64).sqrt() / 2.0;
    const BINS: usize = 48;
    let m = raw.mosaic_view();
    // Collect per-channel, per-bin samples.
    let mut bins: Vec<Vec<Vec<f32>>> = vec![vec![Vec::new(); BINS]; 3];
    for y in (t..t + h).step_by(3) {
        for x in (l..l + w).step_by(3) {
            let c = m.cfa.color(x, y);
            let v = m.get(x, y);
            if v <= 0.02 || v >= 0.95 * raw.clip[c.min(2)] {
                continue;
            }
            let dx = (x as f64 - cx) / r_norm;
            let dy = (y as f64 - cy) / r_norm;
            let r2 = dx * dx + dy * dy;
            let bin = ((r2.sqrt()) * BINS as f64) as usize;
            if bin < BINS {
                bins[c][bin].push(v);
            }
        }
    }
    let mut coeffs = [[0.0; 4]; 3];
    for c in 0..3 {
        // (r², median, weight) per bin.
        let pts: Vec<(f64, f64, f64)> = bins[c]
            .par_iter()
            .enumerate()
            .filter_map(|(i, b)| {
                if b.len() < 32 {
                    return None;
                }
                let mut v = b.clone();
                v.sort_by(f32::total_cmp);
                let med = v[v.len() / 2] as f64;
                let r = (i as f64 + 0.5) / BINS as f64;
                Some((r * r, med, (b.len() as f64).sqrt()))
            })
            .collect();
        if pts.len() < 8 {
            return None;
        }
        // Weighted LS on k0..k3 over powers of r².
        let mut a = [[0.0f64; 4]; 4];
        let mut b = [0.0f64; 4];
        for &(r2, v, wgt) in &pts {
            let basis = [1.0, r2, r2 * r2, r2 * r2 * r2];
            for i in 0..4 {
                for j in 0..4 {
                    a[i][j] += wgt * basis[i] * basis[j];
                }
                b[i] += wgt * basis[i] * v;
            }
        }
        let k = solve4(a, b)?;
        if k[0] <= 0.0 {
            return None;
        }
        coeffs[c] = k;
    }
    Some(Shading { coeffs })
}

fn solve4(mut a: [[f64; 4]; 4], mut b: [f64; 4]) -> Option<[f64; 4]> {
    for col in 0..4 {
        let pivot = (col..4).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        a.swap(col, pivot);
        b.swap(col, pivot);
        if a[col][col].abs() < 1e-12 {
            return None;
        }
        for row in 0..4 {
            if row == col {
                continue;
            }
            let f = a[row][col] / a[col][col];
            for k in col..4 {
                a[row][k] -= f * a[col][k];
            }
            b[row] -= f * b[col];
        }
    }
    Some([
        b[0] / a[0][0],
        b[1] / a[1][1],
        b[2] / a[2][2],
        b[3] / a[3][3],
    ])
}

/// Applies the correction to the mosaic in place (before white balance and
/// demosaicing).
pub fn apply(raw: &mut RawImage, shading: &Shading) {
    let [l, t, w, h] = raw.visible;
    let (cx, cy) = (l as f64 + w as f64 / 2.0, t as f64 + h as f64 / 2.0);
    let r_norm = ((w * w + h * h) as f64).sqrt() / 2.0;
    let (width, cfa) = (raw.width, raw.cfa);
    let shading = *shading;
    raw.mosaic
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, row)| {
            let dy = (y as f64 - cy) / r_norm;
            for (x, v) in row.iter_mut().enumerate() {
                let dx = (x as f64 - cx) / r_norm;
                let r2 = dx * dx + dy * dy;
                let c = cfa.color(x, y);
                *v /= shading.gain(c, r2) as f32;
            }
        });
    // Clip levels fall with the gain at the frame edge; keep the center's
    // (conservative: reconstruction treats fewer pixels as clipped than it
    // could, never more).
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CfaPattern;
    use crate::meta::Meta;

    /// Builds a synthetic flat with known vignetting and a magenta edge
    /// cast; the fit must recover both within 1 %.
    #[test]
    fn recovers_vignetting_and_color_cast() {
        let (w, h) = (1024usize, 768usize);
        let cfa = CfaPattern::new([0, 1, 1, 2], 0, 0);
        let truth = Shading {
            coeffs: [
                [1.0, -0.42, 0.08, -0.01], // red falls less → magenta edges
                [1.0, -0.50, 0.10, -0.02],
                [1.0, -0.38, 0.05, -0.01],
            ],
        };
        let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
        let r_norm = ((w * w + h * h) as f64).sqrt() / 2.0;
        let mut mosaic = vec![0f32; w * h];
        let mut seed = 3u64;
        let mut rnd = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 32) as f64 / (1u64 << 31) as f64 - 1.0
        };
        for y in 0..h {
            for x in 0..w {
                let dx = (x as f64 - cx) / r_norm;
                let dy = (y as f64 - cy) / r_norm;
                let r2 = dx * dx + dy * dy;
                let c = cfa.color(x, y);
                let v = 0.5 * truth.gain(c, r2) * (1.0 + 0.002 * rnd());
                mosaic[y * w + x] = v as f32;
            }
        }
        let mut raw = RawImage {
            width: w,
            height: h,
            visible: [0, 0, w, h],
            mosaic,
            cfa,
            clip: [2.0; 4],
            raw_clip: [u16::MAX; 4],
            wb: [2.0, 1.0, 1.5],
            cam_xyz: None,
            make: "Test".into(),
            model: "Flat".into(),
            orientation: 1,
            meta: Meta::default(),
            black: [0; 4],
            white: 65535,
        };
        let fit = fit_flat(&raw).expect("fit");
        for c in 0..3 {
            for r2 in [0.0f64, 0.2, 0.5, 0.9] {
                let got = fit.gain(c, r2);
                let want = truth.gain(c, r2);
                assert!(
                    (got / want - 1.0).abs() < 0.01,
                    "channel {c} at r²={r2}: {got} vs {want}"
                );
            }
        }
        // Applying the fit flattens the field.
        apply(&mut raw, &fit);
        let m = raw.mosaic_view();
        let center = m.get(w / 2, h / 2);
        let corner = m.get(8, 8);
        assert!(
            (corner / center - 1.0).abs() < 0.02,
            "corner {corner} vs center {center}"
        );
        // Round trip through JSON.
        let json = fit.to_json();
        assert_eq!(Shading::from_json(&json), Some(fit));
    }
}
