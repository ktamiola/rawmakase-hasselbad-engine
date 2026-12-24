//! DNG-style camera profiles: one or two XYZ→camera matrices tagged with
//! standard illuminants, interpolated by correlated color temperature, plus
//! an optional hue/sat table and tone curve (the Natural look).
//!
//! Conventions match the DNG specification: `ColorMatrix` maps XYZ under
//! the calibration illuminant to camera space; interpolation weights run
//! over inverse CCT; the white-balance temperature of a camera neutral is
//! the self-consistent illuminant whose white maps to that neutral.

use crate::mat3::{self, Mat3, Vec3};
use crate::space;

/// A hue/sat/value correction table, as DNG's ProfileHueSatMap: per entry a
/// hue rotation in degrees, a saturation scale and a value scale. Hue is
/// the outer axis, then saturation, then value.
#[derive(Clone, Debug, PartialEq)]
pub struct HsvTable {
    pub hue_div: usize,
    pub sat_div: usize,
    pub val_div: usize,
    /// `hue_div * sat_div * val_div` entries of (ΔH°, S scale, V scale).
    pub entries: Vec<[f32; 3]>,
}

impl HsvTable {
    /// The correction at (hue°, sat 0–1, val 0–1), interpolated as DNG
    /// readers do: linear, hue wrapping, saturation and value clamped.
    pub fn lookup(&self, hue: f64, sat: f64, val: f64) -> [f64; 3] {
        let hs = hue.rem_euclid(360.0) / 360.0 * self.hue_div as f64;
        let h0 = hs.floor() as usize % self.hue_div;
        let h1 = (h0 + 1) % self.hue_div;
        let hf = hs - hs.floor();
        // Saturation samples sit at 0..sat_div-1 over 0..1 (DNG's first
        // entry is sat 0), value likewise.
        let at = |div: usize, t: f64| {
            if div <= 1 {
                return (0usize, 0usize, 0.0);
            }
            let s = t.clamp(0.0, 1.0) * (div - 1) as f64;
            let i = (s.floor() as usize).min(div - 2);
            (i, i + 1, s - i as f64)
        };
        let (s0, s1, sf) = at(self.sat_div, sat);
        let (v0, v1, vf) = at(self.val_div, val);
        let idx = |h: usize, s: usize, v: usize| (h * self.sat_div + s) * self.val_div + v;
        let mut out = [0.0; 3];
        for (h, wh) in [(h0, 1.0 - hf), (h1, hf)] {
            for (s, ws) in [(s0, 1.0 - sf), (s1, sf)] {
                for (v, wv) in [(v0, 1.0 - vf), (v1, vf)] {
                    let e = self.entries[idx(h, s, v)];
                    let w = wh * ws * wv;
                    out[0] += w * e[0] as f64;
                    out[1] += w * e[1] as f64;
                    out[2] += w * e[2] as f64;
                }
            }
        }
        out
    }

    /// Applies the table to one linear RGB value (any RGB working space;
    /// DNG uses ProPhoto primaries). Hue/sat/val as Adobe defines them for
    /// these tables: V = max, S = 1 − min/max.
    pub fn apply(&self, rgb: [f64; 3]) -> [f64; 3] {
        let (r, g, b) = (rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0));
        let v = r.max(g).max(b);
        let mn = r.min(g).min(b);
        if v <= 0.0 {
            return [0.0; 3];
        }
        let s = 1.0 - mn / v;
        if s <= 0.0 {
            let e = self.lookup(0.0, 0.0, v);
            return [r * e[2], g * e[2], b * e[2]];
        }
        let h = {
            let d = v - mn;
            let h = if v == r {
                (g - b) / d % 6.0
            } else if v == g {
                (b - r) / d + 2.0
            } else {
                (r - g) / d + 4.0
            };
            (h * 60.0).rem_euclid(360.0)
        };
        let e = self.lookup(h, s, v.min(1.0));
        let h2 = (h + e[0]).rem_euclid(360.0);
        let s2 = (s * e[1]).clamp(0.0, 1.0);
        let v2 = v * e[2];
        // HSV back to RGB.
        let c = v2 * s2;
        let hp = h2 / 60.0;
        let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
        let (r2, g2, b2) = match hp as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        let m = v2 - c;
        [r2 + m, g2 + m, b2 + m]
    }

    /// An identity table of the given dimensions.
    pub fn identity(hue_div: usize, sat_div: usize, val_div: usize) -> Self {
        Self {
            hue_div,
            sat_div,
            val_div,
            entries: vec![[0.0, 1.0, 1.0]; hue_div * sat_div * val_div],
        }
    }
}

/// A camera profile: up to two XYZ→camera matrices, each under a standard
/// illuminant, with an optional look (tone curve and hue/sat table).
#[derive(Clone, Debug)]
pub struct CameraProfile {
    pub name: String,
    /// Calibration illuminant 1 (EXIF code) and its matrix; the tungsten
    /// end when two are present.
    pub illuminant1: u16,
    pub matrix1: Mat3,
    /// Calibration illuminant 2 and its matrix, the daylight end.
    pub illuminant2: Option<u16>,
    pub matrix2: Option<Mat3>,
    /// Tone curve control points over 0..1 (empty = linear).
    pub tone_curve: Vec<(f32, f32)>,
    pub hsv: Option<HsvTable>,
}

impl CameraProfile {
    /// A matrix-only profile under one illuminant.
    pub fn single(name: &str, illuminant: u16, matrix: Mat3) -> Self {
        Self {
            name: name.into(),
            illuminant1: illuminant,
            matrix1: matrix,
            illuminant2: None,
            matrix2: None,
            tone_curve: Vec::new(),
            hsv: None,
        }
    }

    /// XYZ→camera at `cct`, interpolated over inverse temperature between
    /// the two calibration illuminants (the single matrix when one).
    pub fn xyz_to_cam(&self, cct: f64) -> Mat3 {
        let (Some(m2), Some(i2)) = (self.matrix2, self.illuminant2) else {
            return self.matrix1;
        };
        let t1 = space::illuminant_cct(self.illuminant1);
        let t2 = space::illuminant_cct(i2);
        let (lo, hi, mlo, mhi) = if t1 < t2 {
            (t1, t2, self.matrix1, m2)
        } else {
            (t2, t1, m2, self.matrix1)
        };
        let t = cct.clamp(lo, hi);
        let w = ((1.0 / t) - (1.0 / hi)) / ((1.0 / lo) - (1.0 / hi));
        let mut out = [[0.0; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                out[i][j] = w * mlo[i][j] + (1.0 - w) * mhi[i][j];
            }
        }
        out
    }

    /// The camera response to the assumed illuminant at `cct`, green
    /// normalized to 1: what AsShotNeutral would be for that light.
    pub fn neutral_at(&self, cct: f64) -> Vec3 {
        let (x, y) = space::illuminant_xy(cct);
        let n = mat3::mul_vec(&self.xyz_to_cam(cct), &space::xy_to_xyz(x, y));
        [n[0] / n[1], 1.0, n[2] / n[1]]
    }

    /// The correlated color temperature whose assumed illuminant maps to
    /// the camera `neutral` (green-normalized), solved self-consistently as
    /// DNG does, by bisection on the red/blue balance.
    pub fn neutral_to_cct(&self, neutral: &Vec3) -> f64 {
        let target = (neutral[0] / neutral[2]).ln();
        let ratio = |t: f64| {
            let n = self.neutral_at(t);
            (n[0] / n[2]).ln() - target
        };
        // Red over blue falls as temperature rises.
        let (mut lo, mut hi) = (1800.0, 25000.0);
        let (rlo, rhi) = (ratio(lo), ratio(hi));
        if rlo <= 0.0 {
            return lo;
        }
        if rhi >= 0.0 {
            return hi;
        }
        for _ in 0..60 {
            let mid = 2.0 / (1.0 / lo + 1.0 / hi);
            if ratio(mid) > 0.0 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        2.0 / (1.0 / lo + 1.0 / hi)
    }

    /// Camera→XYZ (D65) for a shot whose as-shot neutral is `neutral`:
    /// the interpolated matrix inverted, then Bradford-adapted from the
    /// shot's illuminant to D65, scaled so the neutral lands on D65 white.
    pub fn cam_to_xyz_d65(&self, neutral: &Vec3) -> Mat3 {
        let cct = self.neutral_to_cct(neutral);
        let cm = self.xyz_to_cam(cct);
        let inv = mat3::inv(&cm).expect("color matrix invertible");
        let (x, y) = space::illuminant_xy(cct);
        let shot_white = space::xy_to_xyz(x, y);
        let adapt = space::bradford(&shot_white, &space::WP_D65);
        let m = mat3::mul(&adapt, &inv);
        // Scale so the neutral maps to Y = 1 exactly.
        let w = mat3::mul_vec(&m, neutral);
        let s = 1.0 / w[1].max(1e-9);
        mat3::scale_rows(&m, &[s, s, s])
    }

    /// Camera→linear sRGB (D65) for the as-shot `neutral`.
    pub fn cam_to_srgb(&self, neutral: &Vec3) -> Mat3 {
        mat3::mul(&space::SRGB_FROM_XYZ_D65, &self.cam_to_xyz_d65(neutral))
    }
}

/// Adobe DNG Converter's XYZ (D65) → camera matrix for the Hasselblad
/// X1D-50c and X1D II 50C (the same sensor and value in Adobe's data; also
/// carried for them by RAWmakase's MIT-licensed camera table).
pub const X1D_XYZ_TO_CAM_D65: Mat3 = [
    [0.5002, -0.0878, 0.0111],
    [-0.4856, 1.1929, 0.3338],
    [-0.1183, 0.2041, 0.7022],
];

/// The X1D family profile used until measured chart data exists: Adobe's
/// D65 matrix as the single calibration.
pub fn x1d_reference() -> CameraProfile {
    CameraProfile::single("HB Reference", space::ILLUMINANT_D65, X1D_XYZ_TO_CAM_D65)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cct_solve_round_trips_through_neutral() {
        let p = x1d_reference();
        for t in [2800.0, 3800.0, 4000.0, 4400.0, 5500.0, 6504.0, 8000.0] {
            let n = p.neutral_at(t);
            let got = p.neutral_to_cct(&n);
            assert!(
                (1.0 / got - 1.0 / t).abs() < 1e-6,
                "{t} K solved as {got} K"
            );
        }
    }

    #[test]
    fn neutral_maps_to_white() {
        let p = x1d_reference();
        let n = p.neutral_at(5200.0);
        let m = p.cam_to_xyz_d65(&n);
        let w = mat3::mul_vec(&m, &n);
        assert!((w[1] - 1.0).abs() < 1e-9);
        // Chromaticity of the mapped neutral is D65.
        let sum = w[0] + w[1] + w[2];
        assert!((w[0] / sum - 0.3127).abs() < 1e-3);
        assert!((w[1] / sum - 0.3290).abs() < 1e-3);
    }

    #[test]
    fn hsv_table_identity_is_identity_and_lookup_interpolates() {
        let id = HsvTable::identity(6, 3, 1);
        let rgb = [0.4, 0.2, 0.6];
        let out = id.apply(rgb);
        for (a, b) in rgb.iter().zip(out) {
            assert!((a - b).abs() < 1e-12);
        }
        let mut t = HsvTable::identity(4, 2, 1);
        // Full saturation entries scale S by 0.5 at every hue.
        for h in 0..4 {
            t.entries[h * 2 + 1] = [0.0, 0.5, 1.0];
        }
        let e = t.lookup(90.0, 0.5, 0.5);
        assert!((e[1] - 0.75).abs() < 1e-9);
    }

    #[test]
    fn two_illuminant_interpolation_hits_both_ends() {
        let m_a = [[0.8, 0.1, 0.0], [0.0, 1.0, 0.1], [0.0, 0.1, 0.5]];
        let m_d = [[0.5, -0.1, 0.0], [-0.4, 1.2, 0.3], [-0.1, 0.2, 0.7]];
        let p = CameraProfile {
            name: "t".into(),
            illuminant1: space::ILLUMINANT_A,
            matrix1: m_a,
            illuminant2: Some(space::ILLUMINANT_D65),
            matrix2: Some(m_d),
            tone_curve: Vec::new(),
            hsv: None,
        };
        assert_eq!(p.xyz_to_cam(2855.6), m_a);
        assert_eq!(p.xyz_to_cam(6504.0), m_d);
        assert_eq!(p.xyz_to_cam(1000.0), m_a);
        let mid = p.xyz_to_cam(4000.0);
        assert!(mid[0][0] < m_a[0][0] && mid[0][0] > m_d[0][0]);
    }
}
