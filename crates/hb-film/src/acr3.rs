//! The DNG default tone curve (ACR3): what RAWmakase's reader applies for
//! a profile without a curve of its own, so what sits under every look on
//! an engine DNG. Sampled at 1025 points in the Adobe DNG SDK
//! ([`crate::acr3_data`]); evaluated as the app evaluates profile curves,
//! linearly between points.

use crate::acr3_data::DEFAULT_TONE;

/// The curve at `x` (clamped to 0..1).
pub fn at(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0) * (DEFAULT_TONE.len() - 1) as f64;
    let i = (x as usize).min(DEFAULT_TONE.len() - 2);
    let t = x - i as f64;
    DEFAULT_TONE[i] as f64 * (1.0 - t) + DEFAULT_TONE[i + 1] as f64 * t
}

/// The exact piecewise-linear inverse of [`at`] on 0..1. The table is
/// strictly increasing after its first entry, so the inverse is unique.
pub fn inv(y: f64) -> f64 {
    if !y.is_finite() || y <= 0.0 {
        return 0.0;
    }
    if y >= 1.0 {
        return 1.0;
    }
    let y32 = y as f32;
    let k = DEFAULT_TONE.partition_point(|&v| v < y32);
    if k == 0 {
        return 0.0;
    }
    if k >= DEFAULT_TONE.len() {
        return 1.0;
    }
    let (y0, y1) = (DEFAULT_TONE[k - 1] as f64, DEFAULT_TONE[k] as f64);
    let t = if y1 > y0 { (y - y0) / (y1 - y0) } else { 0.0 };
    ((k - 1) as f64 + t) / (DEFAULT_TONE.len() - 1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotone_and_endpoints() {
        let mut last = -1.0;
        for i in 0..=2048 {
            let v = at(i as f64 / 2048.0);
            assert!(v >= last);
            last = v;
        }
        assert_eq!(at(0.0), 0.0);
        assert!((at(1.0) - 1.0).abs() < 1e-6);
        // Mid grey lands where the DNG SDK's table puts it (≈ +1.1 EV).
        assert!((at(0.18) - 0.388).abs() < 0.005, "{}", at(0.18));
    }

    #[test]
    fn inverse_round_trips() {
        for i in 0..=1000 {
            let x = i as f64 / 1000.0;
            let y = at(x);
            assert!((inv(y) - x).abs() < 2e-4, "x {x} y {y} inv {}", inv(y));
        }
    }
}
