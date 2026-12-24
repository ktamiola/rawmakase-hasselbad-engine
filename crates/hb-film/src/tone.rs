//! From the look's input back to the scene, and forward again.
//!
//! A look's RGB table receives the photo rendered by its base profile: for
//! an engine DNG (and for RAWmakase Standard) that is the camera matrix
//! followed by the DNG default tone curve (ACR3), applied with Camera
//! Raw's PV2012 hue-preserving operator in linear ProPhoto RGB, then
//! converted to the table's space (sRGB primaries, sRGB encoding). A film
//! cube baked straight from scene values would therefore see
//! display-referred input and stack its contrast on ACR3's.
//!
//! [`display_to_scene`] inverts that rendering exactly on unclipped
//! colors: decode sRGB, to linear ProPhoto, `pv2012(·, acr3⁻¹)` (the
//! operator's documented exact inverse is itself over the inverted curve),
//! back to linear sRGB. Every cube starts with it; [`scene_to_display`]
//! is the forward model, used by the checks to predict what the app hands
//! a look.

use hb_color::mat3::{self, Mat3};
use hb_color::space;

/// Linear sRGB (D65) to linear ProPhoto (D50), Bradford-adapted, and back.
fn prophoto_from_srgb() -> Mat3 {
    let adapt = space::bradford(&space::WP_D65, &space::WP_D50);
    mat3::mul(
        &space::PROPHOTO_FROM_XYZ_D50,
        &mat3::mul(&adapt, &space::XYZ_D65_FROM_SRGB),
    )
}

fn srgb_from_prophoto() -> Mat3 {
    mat3::inv(&prophoto_from_srgb()).expect("the sRGB to ProPhoto matrix inverts")
}

/// Camera Raw's PV2012 profile tone curve operator on a linear ProPhoto
/// pixel, as RAWmakase renders profile curves (measured there on Camera
/// Raw 18.7 across curves and channel permutations; this is a port of that
/// MIT-licensed rule). The curve is applied to mixed endpoints rather than
/// the darkest and brightest channels directly; the mixing keeps the
/// linear hue ratio `r` invariant, so `pv2012(p, f)` is exactly undone by
/// `pv2012(p, f⁻¹)` on unclipped colors.
pub fn pv2012(p: [f64; 3], curve: impl Fn(f64) -> f64) -> [f64; 3] {
    let p = p.map(|v| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    });
    let lo = p[0].min(p[1]).min(p[2]);
    let hi = p[0].max(p[1]).max(p[2]);
    let span = hi - lo;
    if span <= 1e-9 {
        return [curve(hi).clamp(0.0, 1.0); 3];
    }
    let mid = p[0].min(p[1]).max(p[0].max(p[1]).min(p[2]));
    let r = ((mid - lo) / span).clamp(0.0, 1.0);
    let alpha = 0.5 * r * r * (1.0 - r);
    let beta = 0.5 * r * (1.0 - r) * (1.0 - r);
    let x_hi = (1.0 - alpha) * hi + alpha * lo;
    let x_lo = beta * hi + (1.0 - beta) * lo;
    let y_hi = curve(x_hi);
    let y_lo = curve(x_lo);
    let denom = 1.0 - alpha - beta;
    let o_hi = (((1.0 - beta) * y_hi - alpha * y_lo) / denom).clamp(0.0, 1.0);
    let o_lo = ((-beta * y_hi + (1.0 - alpha) * y_lo) / denom).clamp(0.0, 1.0);
    p.map(|v| o_lo + (o_hi - o_lo) * ((v - lo) / span))
}

/// A look-table input (sRGB-encoded, 0..1 per channel) back to the
/// scene-linear sRGB the camera saw, undoing the base profile's ACR3
/// rendering. Negative out-of-gamut remainders are clamped to zero.
pub fn display_to_scene(x: [f64; 3]) -> [f64; 3] {
    let to_pp = prophoto_from_srgb();
    let to_srgb = srgb_from_prophoto();
    let lin = x.map(space::srgb_decode);
    let pp = mat3::mul_vec(&to_pp, &lin).map(|v| v.max(0.0));
    let scene_pp = pv2012(pp, crate::acr3::inv);
    mat3::mul_vec(&to_srgb, &scene_pp).map(|v| v.max(0.0))
}

/// Scene-linear sRGB to the look-table input the app would hand a look:
/// the forward ACR3 rendering, sRGB-encoded. The checks compare this
/// prediction against the installed app's own render of a probe.
pub fn scene_to_display(scene: [f64; 3]) -> [f64; 3] {
    let to_pp = prophoto_from_srgb();
    let to_srgb = srgb_from_prophoto();
    let pp = mat3::mul_vec(&to_pp, &scene.map(|v| v.max(0.0))).map(|v| v.max(0.0));
    let rendered = pv2012(pp, crate::acr3::at);
    mat3::mul_vec(&to_srgb, &rendered).map(|v| space::srgb_encode(v.clamp(0.0, 1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_and_scene_round_trip() {
        // In-gamut, unclipped colors come back within table precision.
        for &scene in &[
            [0.18, 0.18, 0.18],
            [0.4, 0.2, 0.1],
            [0.05, 0.3, 0.6],
            [0.9, 0.85, 0.7],
            [0.02, 0.02, 0.05],
        ] {
            let display = scene_to_display(scene);
            let back = display_to_scene(display);
            for c in 0..3 {
                assert!(
                    (back[c] - scene[c]).abs() < 2e-3,
                    "{scene:?} -> {display:?} -> {back:?}"
                );
            }
        }
    }

    #[test]
    fn grey_follows_the_curve_exactly() {
        let d = scene_to_display([0.18; 3]);
        let expect = hb_color::space::srgb_encode(crate::acr3::at(0.18));
        for c in 0..3 {
            assert!((d[c] - expect).abs() < 1e-6);
        }
    }
}
