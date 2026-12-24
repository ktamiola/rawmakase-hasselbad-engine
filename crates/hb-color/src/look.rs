//! The Natural look: a film-like tone curve and a subtle hue/sat table,
//! plus the banding test every shipped table must pass.

use crate::profile::HsvTable;

/// A monotone cubic (PCHIP) curve through control points on 0..1.
#[derive(Clone, Debug)]
pub struct ToneCurve {
    xs: Vec<f64>,
    ys: Vec<f64>,
    ms: Vec<f64>,
}

impl ToneCurve {
    pub fn new(points: &[(f32, f32)]) -> Self {
        let xs: Vec<f64> = points.iter().map(|p| p.0 as f64).collect();
        let ys: Vec<f64> = points.iter().map(|p| p.1 as f64).collect();
        let n = xs.len();
        assert!(n >= 2, "a curve needs two points");
        // Fritsch–Carlson monotone slopes.
        let mut d = vec![0.0; n - 1];
        for i in 0..n - 1 {
            d[i] = (ys[i + 1] - ys[i]) / (xs[i + 1] - xs[i]).max(1e-12);
        }
        let mut ms = vec![0.0; n];
        ms[0] = d[0];
        ms[n - 1] = d[n - 2];
        for i in 1..n - 1 {
            ms[i] = if d[i - 1] * d[i] <= 0.0 {
                0.0
            } else {
                let w1 = 2.0 * (xs[i + 1] - xs[i]) + (xs[i] - xs[i - 1]);
                let w2 = (xs[i + 1] - xs[i]) + 2.0 * (xs[i] - xs[i - 1]);
                (w1 + w2) / (w1 / d[i - 1] + w2 / d[i])
            };
        }
        Self { xs, ys, ms }
    }

    pub fn eval(&self, x: f64) -> f64 {
        let n = self.xs.len();
        if x <= self.xs[0] {
            return self.ys[0] + self.ms[0] * (x - self.xs[0]);
        }
        if x >= self.xs[n - 1] {
            return self.ys[n - 1] + self.ms[n - 1] * (x - self.xs[n - 1]);
        }
        let i = match self.xs.partition_point(|&v| v <= x) {
            0 => 0,
            p => p - 1,
        };
        let h = self.xs[i + 1] - self.xs[i];
        let t = (x - self.xs[i]) / h;
        let (t2, t3) = (t * t, t * t * t);
        let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        let h10 = t3 - 2.0 * t2 + t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        let h11 = t3 - t2;
        h00 * self.ys[i] + h10 * h * self.ms[i] + h01 * self.ys[i + 1] + h11 * h * self.ms[i + 1]
    }

    pub fn points(&self) -> Vec<(f32, f32)> {
        self.xs
            .iter()
            .zip(&self.ys)
            .map(|(&x, &y)| (x as f32, y as f32))
            .collect()
    }
}

/// The Natural look's tone curve: a gentle film-like S, close to the DNG
/// default curve in the midtones with a slightly softer toe.
pub fn natural_tone_curve() -> Vec<(f32, f32)> {
    vec![
        (0.0, 0.0),
        (0.0625, 0.0442),
        (0.125, 0.1123),
        (0.25, 0.2793),
        (0.5, 0.6005),
        (0.75, 0.8470),
        (0.875, 0.9319),
        (1.0, 1.0),
    ]
}

/// The Natural look's hue/sat table: a mild vibrance that spares skin
/// hues, a touch of sky-blue depth, no value axis so exposure invariance
/// holds. Every entry stays close to its neighbors; `banding_score`
/// enforces that in tests.
pub fn natural_hsv() -> HsvTable {
    let (hue_div, sat_div) = (24usize, 8usize);
    let mut entries = Vec::with_capacity(hue_div * sat_div);
    for h in 0..hue_div {
        let hue = h as f64 / hue_div as f64 * 360.0;
        for s in 0..sat_div {
            let sat = s as f64 / (sat_div - 1) as f64;
            // Vibrance: boost low saturation, fade to nothing when already
            // saturated; halved between 15° and 55° (skin).
            let skin = gauss(hue_dist(hue, 35.0), 25.0);
            let vib = 0.10 * (1.0 - sat).powi(2) * (1.0 - 0.75 * skin);
            // Sky and foliage get a small extra depth.
            let sky = gauss(hue_dist(hue, 225.0), 35.0);
            let leaf = gauss(hue_dist(hue, 110.0), 30.0);
            let sat_scale = 1.0 + vib + 0.04 * sky * (1.0 - sat) + 0.02 * leaf;
            // A gentle hue rotation pulling cyan skies toward blue.
            let hue_shift = 1.5 * sky * (1.0 - 0.5 * sat) - 1.0 * skin * sat;
            entries.push([hue_shift as f32, sat_scale as f32, 1.0]);
        }
    }
    HsvTable {
        hue_div,
        sat_div,
        val_div: 1,
        entries,
    }
}

fn hue_dist(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

fn gauss(d: f64, sigma: f64) -> f64 {
    (-0.5 * (d / sigma).powi(2)).exp()
}

/// How a table can band, measured two ways.
#[derive(Clone, Copy, Debug)]
pub struct BandingReport {
    /// Largest hue-shift jump between adjacent cells, degrees.
    pub hue_jump: f64,
    /// Largest saturation-scale jump between adjacent cells.
    pub sat_jump: f64,
    /// Largest value-scale jump between adjacent cells.
    pub val_jump: f64,
    /// Largest second difference the table *adds* to smooth ramps,
    /// measured on the sRGB-encoded output in 8-bit steps (the identity
    /// table's encoding curvature subtracted). Visible bands need more
    /// than about 1.5 steps.
    pub render_kink: f64,
}

impl BandingReport {
    /// The gate every shipped table must pass.
    pub fn passes(&self) -> bool {
        self.hue_jump <= 4.0
            && self.sat_jump <= 0.10
            && self.val_jump <= 0.05
            && self.render_kink <= 1.5
    }
}

/// Measures banding: entry-space smoothness (large neighbor jumps are
/// what produced visible bands in published Hasselblad profiles) and the
/// rendered kink ramps pick up beyond the identity table's own encoding
/// curvature.
pub fn banding(hsv: &HsvTable) -> BandingReport {
    // Entry jumps, hue wrapping, within each value plane.
    let (hd, sd, vd) = (hsv.hue_div, hsv.sat_div, hsv.val_div);
    let idx = |h: usize, s: usize, v: usize| (h * sd + s) * vd + v;
    let (mut hue_jump, mut sat_jump, mut val_jump) = (0.0f64, 0.0f64, 0.0f64);
    for v in 0..vd {
        for s in 0..sd {
            for h in 0..hd {
                for (h2, s2) in [((h + 1) % hd, s), (h, (s + 1).min(sd - 1))] {
                    let a = hsv.entries[idx(h, s, v)];
                    let b = hsv.entries[idx(h2, s2, v)];
                    hue_jump = hue_jump.max((a[0] - b[0]).abs() as f64);
                    sat_jump = sat_jump.max((a[1] - b[1]).abs() as f64);
                    val_jump = val_jump.max((a[2] - b[2]).abs() as f64);
                }
            }
        }
    }

    let steps = 1024;
    let ramps: Vec<Box<dyn Fn(f64) -> [f64; 3]>> = vec![
        // A pale sky fading from blue through gray to warm yellow.
        Box::new(|t| {
            let b = 0.6 + 0.2 * (1.0 - t);
            [0.55 + 0.25 * t, 0.62, b - 0.18 * t]
        }),
        // A saturation sweep inside one hue.
        Box::new(|t| [0.5, 0.5 - 0.35 * t, 0.5 - 0.45 * t]),
        // A brightness ramp of a fixed chromaticity.
        Box::new(|t| [0.9 * t + 0.02, 0.7 * t + 0.02, 0.5 * t + 0.02]),
        // A full hue sweep at moderate saturation.
        Box::new(|t| {
            let h = t * 360.0_f64.to_radians() * 0.9;
            [
                0.5 + 0.2 * h.cos(),
                0.5 + 0.2 * (h - 2.094).cos(),
                0.5 + 0.2 * (h + 2.094).cos(),
            ]
        }),
    ];
    let mut render_kink = 0.0f64;
    for ramp in &ramps {
        let encode = |rgb: [f64; 3]| {
            rgb.map(|v| crate::space::srgb_encode(v.clamp(0.0, 4.0)) * 255.0)
        };
        let out: Vec<[f64; 3]> = (0..steps)
            .map(|i| encode(hsv.apply(ramp(i as f64 / (steps - 1) as f64))))
            .collect();
        let base: Vec<[f64; 3]> = (0..steps)
            .map(|i| encode(ramp(i as f64 / (steps - 1) as f64)))
            .collect();
        for c in 0..3 {
            for i in 1..steps - 1 {
                let d2 = (out[i + 1][c] - 2.0 * out[i][c] + out[i - 1][c]).abs();
                let d2_base = (base[i + 1][c] - 2.0 * base[i][c] + base[i - 1][c]).abs();
                render_kink = render_kink.max(d2 - d2_base);
            }
        }
    }
    BandingReport {
        hue_jump,
        sat_jump,
        val_jump,
        render_kink,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_curve_is_monotone_and_hits_points() {
        let c = ToneCurve::new(&natural_tone_curve());
        let mut last = -1.0;
        for i in 0..=1000 {
            let v = c.eval(i as f64 / 1000.0);
            assert!(v >= last - 1e-9, "not monotone at {i}");
            last = v;
        }
        assert!((c.eval(0.0)).abs() < 1e-6);
        assert!((c.eval(1.0) - 1.0).abs() < 1e-6);
        assert!((c.eval(0.5) - 0.6005).abs() < 1e-6);
    }

    #[test]
    fn natural_look_does_not_band() {
        let id = banding(&HsvTable::identity(24, 8, 1));
        assert!(id.hue_jump == 0.0 && id.render_kink < 1e-9, "{id:?}");
        let natural = banding(&natural_hsv());
        assert!(natural.passes(), "natural fails the gate: {natural:?}");
        // A deliberately broken table (one wild cell, as a bad fit makes)
        // must be caught by both measures.
        let mut broken = natural_hsv();
        let n = broken.entries.len();
        broken.entries[n / 2] = [40.0, 0.2, 1.0];
        let b = banding(&broken);
        assert!(!b.passes(), "broken table passed: {b:?}");
        assert!(b.hue_jump > 30.0, "{b:?}");
    }

    #[test]
    fn natural_look_is_exposure_invariant() {
        let t = natural_hsv();
        let rgb = [0.3, 0.22, 0.14];
        let a = t.apply(rgb);
        let b = t.apply(rgb.map(|v| v * 3.0));
        for c in 0..3 {
            let ratio = b[c] / a[c];
            assert!((ratio - 3.0).abs() < 1e-6, "channel {c}: {ratio}");
        }
    }
}
