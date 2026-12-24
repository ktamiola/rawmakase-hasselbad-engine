//! Grain settings per film and format, calibrated against the published
//! granularity through RAWmakase's own grain model.
//!
//! The app's Effects > Grain follows Camera Raw's (measured there); the
//! field simulation below is a port of that MIT-licensed model, kept here
//! so the calibration computes with exactly the noise the app will add.
//!
//! Calibration: the published diffuse RMS granularity is a density
//! standard deviation read through a 48 µm aperture at density 1.0. On a
//! normal print that becomes an L* fluctuation of about 50·σ_D per
//! aperture-sized patch (dL*/dD at mid grey ≈ ln10 · 116/3 · Y^⅓). The
//! simulation box-averages the app's grain over the same aperture, scaled
//! to the film format, and solves the Amount that reaches the target.
//! Kodak's color negatives publish only a Print Grain Index; those are
//! mapped onto an equivalent RMS by rank and labelled approximate.

use crate::films::{Film, Kind};

/// The negative the grain is scaled to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// 6x6 on 120 film: a 56 mm wide negative, the Hasselblad's.
    Square6x6,
    /// A 36 mm wide negative, for comparison.
    F35mm,
}

impl Format {
    pub fn width_um(self) -> f64 {
        match self {
            Format::Square6x6 => 56_000.0,
            Format::F35mm => 36_000.0,
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Format::Square6x6 => "6x6",
            Format::F35mm => "35mm",
        }
    }
    pub fn suffix(self) -> &'static str {
        match self {
            Format::Square6x6 => "",
            Format::F35mm => " 35mm",
        }
    }
}

/// Grain slider values, in the app's units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrainSettings {
    pub amount: f64,
    pub size: f64,
    pub roughness: f64,
}

/// The granularity target: the published RMS, or a ranked equivalent for
/// films with only a Print Grain Index, or an estimate for makers that
/// publish neither. `approximate` says which.
pub fn rms_target(film: &Film) -> (f64, bool) {
    if let Some(grain) = &film.grain {
        match grain.scale.as_str() {
            "rms" => return (grain.value, false),
            // Ranked mapping anchored at the published threshold (25 is
            // the visual threshold): approximate by construction.
            "pgi-6x6-8x10" => return (6.0 + (grain.value - 25.0).max(0.0) * 0.38, true),
            // Fujifilm's color-negative RMS is on its own scale; the sheet
            // says it compares with nothing, so it never calibrates.
            _ => {}
        }
        if let Some(rms) = grain.calibration_rms {
            return (rms, true);
        }
    }
    // Nothing published and no documented estimate: fall back on the
    // film's class and speed.
    let base = match film.kind {
        Kind::Bw => 8.0,
        Kind::ColorNegative => 9.0,
        Kind::Slide => 8.0,
    };
    (base * (film.iso as f64 / 100.0).sqrt().max(0.5), true)
}

/// The grain settings for `film` on `format`, calibrated at the X1D's
/// 8272-pixel edge (the Size share and the aperture ratio are both
/// resolution-relative, so the result holds at other sizes).
pub fn calibrate(film: &Film, format: Format) -> GrainSettings {
    const EDGE: f64 = 8272.0;
    let width_px = film.grain_um / format.width_um() * EDGE;
    // Camera Raw's Size: grain width as a share of the long edge,
    // width_px = (0.1555 + 3.627·size01) · edge/6000.
    let size01 = ((width_px * 6000.0 / EDGE - 0.1555) / 3.627).clamp(0.0, 1.0);
    let (rms, _) = rms_target(film);
    let sigma_d = rms / 1000.0;
    let target_l = 50.0 * sigma_d;
    let aperture_px = 48.0 / format.width_um() * EDGE;
    let sim = field_sigma(1.0, size01, 0.5, EDGE, aperture_px);
    let sigma_l_at_full = sim * 98.0;
    let amount01 = (target_l / sigma_l_at_full.max(1e-6)).clamp(0.0, 1.0);
    GrainSettings {
        amount: (amount01 * 100.0).round(),
        size: (size01 * 100.0).round(),
        roughness: 50.0,
    }
}

/// "Grain off".
pub const OFF: GrainSettings = GrainSettings {
    amount: 0.0,
    size: 0.0,
    roughness: 50.0,
};

/// The RMS-equivalent granularity the rounded settings actually reach, for
/// the check against the published figure.
pub fn achieved_rms(settings: &GrainSettings, format: Format) -> f64 {
    const EDGE: f64 = 8272.0;
    let aperture_px = 48.0 / format.width_um() * EDGE;
    let sigma = field_sigma(
        settings.amount / 100.0,
        settings.size / 100.0,
        settings.roughness / 100.0,
        EDGE,
        aperture_px,
    );
    sigma * 98.0 / 50.0 * 1000.0
}

// --- The app's grain field, ported for the calibration (MIT, from
// RAWmakase's `develop/effects/grain.rs`, itself fitted to Camera Raw). ---

const REFERENCE_EDGE: f64 = 6000.0;
const WIDTH_BASE: f64 = 0.1555;
const WIDTH_PER_SIZE: f64 = 3.627;
const ROUGHNESS: [f64; 3] = [0.0, 0.5, 1.0];
const ROUGHNESS_WIDTH: [f64; 3] = [1.1487, 1.0, 1.4675];
const ROUGHNESS_COARSE: [f64; 3] = [0.1546, 0.1132, 0.2058];
const ROUGHNESS_FINE: [f64; 3] = [1.8644, 1.0, 1.0];
const FINE: f64 = 0.3538;
const FINE_FADE: f64 = 0.7055;
/// Strength over encoded luminance, mid grey ≈ 1.
const LUMINANCE: [f64; 9] = [0.0, 0.023, 0.156, 0.41, 0.62, 0.8, 0.91, 0.964, 1.0];
const LUMINANCE_GAIN: [f64; 9] = [0.0, 0.5, 1.14, 1.08, 1.0, 0.94, 0.86, 0.61, 0.3];

fn interpolate(x: f64, xs: &[f64], ys: &[f64]) -> f64 {
    let i = xs.partition_point(|v| *v <= x).clamp(1, xs.len() - 1);
    let t = ((x - xs[i - 1]) / (xs[i] - xs[i - 1])).clamp(0.0, 1.0);
    ys[i - 1] + (ys[i] - ys[i - 1]) * t
}

fn hash(x: i32, y: i32, seed: u32) -> f64 {
    let mut v = (x as u32).wrapping_mul(0x9e37_79b9) ^ (y as u32).wrapping_mul(0x85eb_ca6b) ^ seed;
    v ^= v >> 16;
    v = v.wrapping_mul(0x7feb_352d);
    v ^= v >> 15;
    v = v.wrapping_mul(0x846c_a68b);
    v ^= v >> 16;
    v as f64 / u32::MAX as f64 * 2.0 - 1.0
}

fn value_noise(x: f64, y: f64, cell: f64, seed: u32) -> f64 {
    let x = x / cell;
    let y = y / cell;
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let smooth = |v: f64| v * v * (3.0 - 2.0 * v);
    let a = smooth(x - ix as f64);
    let b = smooth(y - iy as f64);
    let n = hash(ix, iy, seed) * (1.0 - a) + hash(ix + 1, iy, seed) * a;
    let m = hash(ix, iy + 1, seed) * (1.0 - a) + hash(ix + 1, iy + 1, seed) * a;
    n * (1.0 - b) + m * b
}

/// The grain's standard deviation on flat mid grey, box-averaged over
/// `aperture_px`, at full resolution (scale 1), in encoded-value units.
fn field_sigma(amount01: f64, size01: f64, roughness01: f64, edge: f64, aperture_px: f64) -> f64 {
    let f = roughness01;
    let width = (WIDTH_BASE + WIDTH_PER_SIZE * size01) * edge / REFERENCE_EDGE
        * interpolate(f, &ROUGHNESS, &ROUGHNESS_WIDTH);
    let cell = 2.0 * width;
    let coarse_w = interpolate(f, &ROUGHNESS, &ROUGHNESS_COARSE);
    let fine_w = FINE * (-width / FINE_FADE).exp() * interpolate(f, &ROUGHNESS, &ROUGHNESS_FINE);
    let strength = interpolate(0.46, &LUMINANCE, &LUMINANCE_GAIN);
    let seed = 0x5eed_u32;
    let ap = aperture_px.max(1.0) as usize;
    // Enough patches for a stable deviation.
    let patches = 24usize;
    let mut sum = 0.0;
    let mut sum2 = 0.0;
    for py in 0..patches {
        for px in 0..patches {
            let mut acc = 0.0;
            for y in 0..ap {
                for x in 0..ap {
                    let gx = (px * ap + x) as f64;
                    let gy = (py * ap + y) as f64;
                    let coarse = value_noise(gx, gy, cell, seed);
                    let fine = hash(gx as i32, gy as i32, seed ^ 0x21f09);
                    acc += (coarse * coarse_w + fine * fine_w) * amount01 * strength;
                }
            }
            let v = acc / (ap * ap) as f64;
            sum += v;
            sum2 += v * v;
        }
    }
    let n = (patches * patches) as f64;
    let mean = sum / n;
    (sum2 / n - mean * mean).max(0.0).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::films;

    #[test]
    fn calibration_orders_films_and_formats() {
        let films = films::all().unwrap();
        let portra = films.iter().find(|f| f.id == "portra-400").unwrap();
        let trix = films.iter().find(|f| f.id == "tri-x-400").unwrap();
        let p6 = calibrate(portra, Format::Square6x6);
        let t6 = calibrate(trix, Format::Square6x6);
        let t35 = calibrate(trix, Format::F35mm);
        // Tri-X is grainier than Portra 400; 35mm is grainier than 6x6.
        assert!(t6.amount > p6.amount, "{t6:?} vs {p6:?}");
        assert!(t35.size > t6.size, "{t35:?} vs {t6:?}");
        assert!(t6.amount > 0.0 && t6.amount <= 100.0);
        assert!(t6.size > 0.0 && t6.size < 100.0);
    }

    /// The published cross-check from the app's own tests: the ported
    /// field's per-pixel deviation times 98 matches Camera Raw's measured
    /// L* spread within 20%.
    #[test]
    fn ported_field_matches_camera_raw_anchor() {
        // amount 0.5, size 0.25, roughness 0.5 at 3000 px: CR measures 5.06.
        let sigma = field_sigma(0.5, 0.25, 0.5, 3000.0, 1.0) * 98.0;
        assert!(
            (sigma / 5.06 - 1.0).abs() < 0.2,
            "per-pixel sigma {sigma} vs Camera Raw 5.06"
        );
    }
}
