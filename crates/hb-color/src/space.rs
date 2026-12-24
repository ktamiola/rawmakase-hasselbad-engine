//! CIE spaces, white points, chromatic adaptation and RGB working spaces.

use crate::mat3::{self, Mat3, Vec3};

/// D65, the 2° observer, scaled to Y = 1.
pub const WP_D65: Vec3 = [0.95047, 1.0, 1.08883];
/// D50.
pub const WP_D50: Vec3 = [0.96422, 1.0, 0.82521];
/// Standard illuminant A (tungsten, 2856 K).
pub const WP_A: Vec3 = [1.09850, 1.0, 0.35585];

/// EXIF/DNG CalibrationIlluminant code for standard illuminant A.
pub const ILLUMINANT_A: u16 = 17;
/// EXIF/DNG CalibrationIlluminant code for D65.
pub const ILLUMINANT_D65: u16 = 21;
/// EXIF/DNG CalibrationIlluminant code for D50.
pub const ILLUMINANT_D50: u16 = 23;

/// The correlated color temperature a DNG reader assumes for an
/// illuminant code (Adobe's table values).
pub fn illuminant_cct(code: u16) -> f64 {
    match code {
        ILLUMINANT_A => 2855.6,
        ILLUMINANT_D50 => 5000.7,
        ILLUMINANT_D65 => 6504.0,
        _ => 5000.7,
    }
}

pub fn illuminant_white(code: u16) -> Vec3 {
    match code {
        ILLUMINANT_A => WP_A,
        ILLUMINANT_D65 => WP_D65,
        _ => WP_D50,
    }
}

/// The Bradford cone response matrix.
const BRADFORD: Mat3 = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

/// Bradford chromatic adaptation from white `src` to white `dst` (XYZ).
pub fn bradford(src: &Vec3, dst: &Vec3) -> Mat3 {
    let bi = mat3::inv(&BRADFORD).expect("Bradford is invertible");
    let s = mat3::mul_vec(&BRADFORD, src);
    let d = mat3::mul_vec(&BRADFORD, dst);
    let gain = [d[0] / s[0], d[1] / s[1], d[2] / s[2]];
    mat3::mul(&bi, &mat3::scale_rows(&BRADFORD, &gain))
}

/// XYZ (D65) to linear sRGB / Rec. 709 primaries (IEC 61966-2-1).
pub const SRGB_FROM_XYZ_D65: Mat3 = [
    [3.2404542, -1.5371385, -0.4985314],
    [-0.9692660, 1.8760108, 0.0415560],
    [0.0556434, -0.2040259, 1.0572252],
];

/// Linear sRGB to XYZ (D65).
pub const XYZ_D65_FROM_SRGB: Mat3 = [
    [0.4124564, 0.3575761, 0.1804375],
    [0.2126729, 0.7151522, 0.0721750],
    [0.0193339, 0.1191920, 0.9503041],
];

/// XYZ (D50) to linear ProPhoto RGB.
pub const PROPHOTO_FROM_XYZ_D50: Mat3 = [
    [1.3459433, -0.2556075, -0.0511118],
    [-0.5445989, 1.5081673, 0.0205351],
    [0.0, 0.0, 1.2118128],
];

/// The sRGB transfer function, linear to encoded, signed around zero.
pub fn srgb_encode(v: f64) -> f64 {
    let (s, a) = (v.signum(), v.abs());
    s * if a <= 0.0031308 {
        12.92 * a
    } else {
        1.055 * a.powf(1.0 / 2.4) - 0.055
    }
}

/// The sRGB transfer function, encoded to linear, signed around zero.
pub fn srgb_decode(v: f64) -> f64 {
    let (s, a) = (v.signum(), v.abs());
    s * if a <= 0.04045 {
        a / 12.92
    } else {
        ((a + 0.055) / 1.055).powf(2.4)
    }
}

fn lab_f(t: f64) -> f64 {
    const D: f64 = 6.0 / 29.0;
    if t > D * D * D {
        t.cbrt()
    } else {
        t / (3.0 * D * D) + 4.0 / 29.0
    }
}

fn lab_f_inv(t: f64) -> f64 {
    const D: f64 = 6.0 / 29.0;
    if t > D {
        t * t * t
    } else {
        3.0 * D * D * (t - 4.0 / 29.0)
    }
}

/// XYZ to CIELAB under white `wp`.
pub fn xyz_to_lab(xyz: &Vec3, wp: &Vec3) -> Vec3 {
    let f = [
        lab_f(xyz[0] / wp[0]),
        lab_f(xyz[1] / wp[1]),
        lab_f(xyz[2] / wp[2]),
    ];
    [116.0 * f[1] - 16.0, 500.0 * (f[0] - f[1]), 200.0 * (f[1] - f[2])]
}

/// CIELAB to XYZ under white `wp`.
pub fn lab_to_xyz(lab: &Vec3, wp: &Vec3) -> Vec3 {
    let fy = (lab[0] + 16.0) / 116.0;
    [
        wp[0] * lab_f_inv(fy + lab[1] / 500.0),
        wp[1] * lab_f_inv(fy),
        wp[2] * lab_f_inv(fy - lab[2] / 200.0),
    ]
}

/// XYZ of the chromaticity (x, y) scaled to Y = 1.
pub fn xy_to_xyz(x: f64, y: f64) -> Vec3 {
    [x / y, 1.0, (1.0 - x - y) / y]
}

/// The chromaticity of the Planckian radiator at `t` kelvin (Kim et al.
/// cubic spline approximation, 1667–25000 K).
pub fn planck_xy(t: f64) -> (f64, f64) {
    let t = t.clamp(1667.0, 25000.0);
    let (t2, t3) = (t * t, t * t * t);
    let x = if t <= 4000.0 {
        -0.2661239e9 / t3 - 0.2343589e6 / t2 + 0.8776956e3 / t + 0.179910
    } else {
        -3.0258469e9 / t3 + 2.1070379e6 / t2 + 0.2226347e3 / t + 0.240390
    };
    let (x2, x3) = (x * x, x * x * x);
    let y = if t <= 2222.0 {
        -1.1063814 * x3 - 1.34811020 * x2 + 2.18555832 * x - 0.20219683
    } else if t <= 4000.0 {
        -0.9549476 * x3 - 1.37418593 * x2 + 2.09137015 * x - 0.16748867
    } else {
        3.0817580 * x3 - 5.87338670 * x2 + 3.75112997 * x - 0.37001483
    };
    (x, y)
}

/// The chromaticity of the CIE daylight locus at `t` kelvin (4000–25000 K).
pub fn daylight_xy(t: f64) -> (f64, f64) {
    let t = t.clamp(4000.0, 25000.0);
    let (t2, t3) = (t * t, t * t * t);
    let x = if t <= 7000.0 {
        0.244063 + 0.09911e3 / t + 2.9678e6 / t2 - 4.6070e9 / t3
    } else {
        0.237040 + 0.24748e3 / t + 1.9018e6 / t2 - 2.0064e9 / t3
    };
    let y = -3.0 * x * x + 2.870 * x - 0.275;
    (x, y)
}

/// The white an interpolated camera profile assumes at `t` kelvin: the
/// daylight locus from 4500 K up, the Planckian below 3500 K, blended
/// smoothly between so temperature solving has no seam.
pub fn illuminant_xy(t: f64) -> (f64, f64) {
    if t >= 4500.0 {
        daylight_xy(t)
    } else if t <= 3500.0 {
        planck_xy(t)
    } else {
        let w = (t - 3500.0) / 1000.0;
        let (px, py) = planck_xy(t);
        let (dx, dy) = daylight_xy(t.max(4000.0));
        (px + w * (dx - px), py + w * (dy - py))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lab_round_trips_and_white_is_100() {
        let lab = xyz_to_lab(&WP_D65, &WP_D65);
        assert!((lab[0] - 100.0).abs() < 1e-9 && lab[1].abs() < 1e-9 && lab[2].abs() < 1e-9);
        let xyz = [0.3, 0.4, 0.2];
        let back = lab_to_xyz(&xyz_to_lab(&xyz, &WP_D50), &WP_D50);
        for (a, b) in xyz.iter().zip(back) {
            assert!((a - b).abs() < 1e-12);
        }
    }

    #[test]
    fn bradford_maps_whites_exactly() {
        let m = bradford(&WP_A, &WP_D65);
        let w = mat3::mul_vec(&m, &WP_A);
        for (a, b) in w.iter().zip(WP_D65) {
            assert!((a - b).abs() < 1e-9);
        }
    }

    #[test]
    fn srgb_matrices_are_inverses_and_transfer_round_trips() {
        let p = mat3::mul(&SRGB_FROM_XYZ_D65, &XYZ_D65_FROM_SRGB);
        for (r, row) in p.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                assert!((v - if r == c { 1.0 } else { 0.0 }).abs() < 2e-4);
            }
        }
        for v in [-0.2, 0.0, 0.001, 0.2, 1.0] {
            assert!((srgb_decode(srgb_encode(v)) - v).abs() < 1e-12);
        }
    }

    #[test]
    fn loci_pass_near_standard_whites() {
        let (x, y) = daylight_xy(6504.0);
        assert!((x - 0.3127).abs() < 2e-3 && (y - 0.3290).abs() < 2e-3);
        let (x, y) = planck_xy(2856.0);
        assert!((x - 0.4476).abs() < 3e-3 && (y - 0.4074).abs() < 3e-3);
    }
}
