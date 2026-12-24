//! The black and white model: a film's digitised characteristic curve
//! printed onto a paper curve, driven by a channel mix derived from its
//! spectral sensitivity.
//!
//! Classic sensitometry, kept simple and documented:
//!
//! - Scene luminance through the film's spectral mix gives exposure;
//!   metered mid grey is placed one log10 unit above the film's 0.1-over-fog
//!   speed point, the usual meter calibration.
//! - The film's density comes from the published curve (linear between the
//!   digitised points, extended flat below and with a softening shoulder
//!   above the published range).
//! - The "print" is a paper curve with a straight middle and soft toe and
//!   shoulder (Dmin 0.05, Dmax 2.05), its gradient chosen per film so the
//!   mid-tone contrast of the print is normal (overall gamma ≈ 1.05, the
//!   standard print aim): what a printer does by choosing a paper grade.
//!   A final exposure trim anchors mid grey at 18% reflectance exactly.
//!
//! This is modelled from datasheets, not measured against scanned film,
//! and the window says so.

use crate::films::Bw;

const PAPER_DMIN: f64 = 0.05;
const PAPER_DMAX: f64 = 2.05;
/// The overall (scene to print) mid-tone gamma the paper grade is chosen
/// to reach: the standard aim for a normal print.
const TARGET_GAMMA: f64 = 1.05;

/// A film's tone model, ready to evaluate.
#[derive(Clone, Debug)]
pub struct BwModel {
    /// Scene-linear sRGB mix, normalized to sum 1.
    pub weights: [f64; 3],
    curve: Vec<[f64; 2]>,
    /// Relative log exposure of metered mid grey.
    log_e_mid: f64,
    /// The paper's straight-line gradient (density per log10 exposure).
    gamma_paper: f64,
    /// Where mid grey sits on the paper's 0..1 density fraction.
    p_mid: f64,
    /// Film density at mid grey.
    d_mid: f64,
    /// Print exposure trim anchoring mid grey exactly.
    trim: f64,
}

/// Film density at relative log exposure `x`: linear between the digitised
/// points, flat below the first, and above the last a shoulder that
/// continues at the final slope for half a log unit and then flattens.
fn film_density(curve: &[[f64; 2]], x: f64) -> f64 {
    let first = curve[0];
    let last = curve[curve.len() - 1];
    if x <= first[0] {
        return first[1];
    }
    if x >= last[0] {
        let prev = curve[curve.len() - 2];
        let slope = (last[1] - prev[1]) / (last[0] - prev[0]).max(1e-6);
        let over = x - last[0];
        // Roll the slope off over half a log unit: a soft shoulder in
        // place of data the sheets do not publish.
        let soft = 0.5 * (1.0 - (-over / 0.5).exp());
        return last[1] + slope * soft.min(over);
    }
    let i = curve.partition_point(|p| p[0] <= x).saturating_sub(1);
    let (a, b) = (curve[i], curve[i + 1]);
    let t = (x - a[0]) / (b[0] - a[0]).max(1e-9);
    a[1] + (b[1] - a[1]) * t
}

/// 0..1 with a straight middle and soft knees at both ends: the shape of a
/// paper curve's density fraction. The knee half-width is in the same
/// units as `u`.
fn soft_clip01(u: f64) -> f64 {
    const K: f64 = 0.08;
    let softplus = |z: f64| {
        if z > 30.0 {
            z
        } else {
            (1.0 + z.exp()).ln()
        }
    };
    let lo = K * softplus(u / K);
    1.0 - K * softplus((1.0 - lo) / K).min(1.0 / K) // clamp keeps it finite
}

impl BwModel {
    pub fn new(bw: &Bw, weights: [f64; 3]) -> Self {
        let curve = bw.curve.clone();
        let fog = curve[0][1];
        // Speed point: density 0.1 over base and fog; mid grey one log10
        // unit further up, as meters place it.
        let speed = {
            let target = fog + 0.1;
            let mut x = curve[0][0];
            for w in curve.windows(2) {
                let (a, b) = (w[0], w[1]);
                if a[1] <= target && b[1] >= target {
                    let t = (target - a[1]) / (b[1] - a[1]).max(1e-9);
                    x = a[0] + (b[0] - a[0]) * t;
                    break;
                }
            }
            x
        };
        let log_e_mid = speed + 1.0;
        let d_mid = film_density(&curve, log_e_mid);
        // The film's local gamma around mid grey, over ±1/3 log unit.
        let g_film = (film_density(&curve, log_e_mid + 0.33)
            - film_density(&curve, log_e_mid - 0.33))
            / 0.66;
        // Mid grey prints at 18% reflectance over paper white; the paper's
        // straight-line gradient reaches the target overall gamma.
        let d_print_mid = PAPER_DMIN - (0.18f64).log10();
        let p_mid = (d_print_mid - PAPER_DMIN) / (PAPER_DMAX - PAPER_DMIN);
        let gamma_paper = TARGET_GAMMA / g_film.max(0.2);
        let sum: f64 = weights.iter().sum();
        let mut model = Self {
            weights: weights.map(|w| w / sum.max(1e-9)),
            curve,
            log_e_mid,
            gamma_paper,
            p_mid,
            d_mid,
            trim: 1.0,
        };
        // The soft knees shift mid grey by a hair; trim the print exposure
        // so it lands exactly.
        model.trim = 0.18 / model.tone(0.18);
        model
    }

    /// Print reflectance (0..1, paper white = 1) for a scene luminance
    /// (0..∞, mid grey 0.18).
    pub fn tone(&self, lum: f64) -> f64 {
        let lum = lum.max(1e-6);
        let log_e = self.log_e_mid + (lum / 0.18).log10();
        let d_film = film_density(&self.curve, log_e);
        // More negative density holds back print exposure: up on the
        // paper's density fraction is darker.
        let a = PAPER_DMAX - PAPER_DMIN;
        let u = self.p_mid - self.gamma_paper * (d_film - self.d_mid) / a;
        let d_print = PAPER_DMIN + a * soft_clip01(u);
        (10f64.powf(-(d_print - PAPER_DMIN)) * self.trim).min(1.0)
    }

    /// Scene luminance for a scene-linear sRGB pixel, through the film's
    /// channel mix.
    pub fn luminance(&self, scene: [f64; 3]) -> f64 {
        self.weights[0] * scene[0] + self.weights[1] * scene[1] + self.weights[2] * scene[2]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::films;

    fn tri_x() -> BwModel {
        let films = films::all().unwrap();
        let f = films.iter().find(|f| f.id == "tri-x-400").unwrap();
        // Luminance-ish weights; the real ones come from the spectral mix.
        BwModel::new(f.bw.as_ref().unwrap(), [0.25, 0.6, 0.15])
    }

    #[test]
    fn mid_grey_prints_at_mid_grey() {
        let m = tri_x();
        assert!((m.tone(0.18) - 0.18).abs() < 1e-3, "{}", m.tone(0.18));
    }

    #[test]
    fn endpoints_behave_like_a_print() {
        let m = tri_x();
        assert!(m.tone(1.0) > 0.75, "white prints light: {}", m.tone(1.0));
        assert!(
            m.tone(0.011) < 0.04,
            "deep shadow prints dark: {}",
            m.tone(0.011)
        );
        // Monotone over the working range.
        let mut last = 0.0;
        for i in 1..=300 {
            let v = m.tone(i as f64 / 100.0 * 0.02);
            assert!(v >= last - 1e-9);
            last = v;
        }
    }
}
