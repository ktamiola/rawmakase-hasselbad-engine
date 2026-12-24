//! The measurement probe: a patch chart of known scene-linear sRGB values
//! written as a linear DNG whose camera space *is* sRGB, so what the app
//! renders from it is exactly the base-profile rendering of those values.

use anyhow::{ensure, Result};
use hb_color::space;
use hb_engine::RgbImage;

/// Patch geometry.
pub const PATCH: usize = 32;
pub const GAP: usize = 8;
pub const COLS: usize = 12;
pub const MARGIN: usize = 16;

/// The probe's scene values: a grey ramp, the classic 24-patch chart's
/// sRGB aim values, hue and saturation sweeps, and a few skin tones. All
/// scaled to 0.92 so nothing sits in the camera-clip logic.
pub fn patches() -> Vec<[f64; 3]> {
    let mut out = Vec::new();
    // 33-step grey ramp, uniform in encoding.
    for i in 0..33 {
        let lin = space::srgb_decode(i as f64 / 32.0) * 0.92;
        out.push([lin; 3]);
    }
    // ColorChecker-style aim values (sRGB 8-bit, the common averages).
    const CC24: [[u8; 3]; 24] = [
        [115, 82, 68],
        [194, 150, 130],
        [98, 122, 157],
        [87, 108, 67],
        [133, 128, 177],
        [103, 189, 170],
        [214, 126, 44],
        [80, 91, 166],
        [193, 90, 99],
        [94, 60, 108],
        [157, 188, 64],
        [224, 163, 46],
        [56, 61, 150],
        [70, 148, 73],
        [175, 54, 60],
        [231, 199, 31],
        [187, 86, 149],
        [8, 133, 161],
        [243, 243, 242],
        [200, 200, 200],
        [160, 160, 160],
        [122, 122, 121],
        [85, 85, 85],
        [52, 52, 52],
    ];
    for c in CC24 {
        out.push(c.map(|v| space::srgb_decode(v as f64 / 255.0) * 0.92));
    }
    // Hue sweep at four saturations, HSV value 0.75.
    for h in 0..12 {
        for s in [0.25, 0.5, 0.75, 1.0] {
            let rgb = hsv(h as f64 * 30.0, s, 0.75);
            out.push(rgb.map(|v| space::srgb_decode(v) * 0.92));
        }
    }
    // Skin spots across tones.
    for c in [
        [244, 194, 194],
        [224, 172, 138],
        [198, 134, 94],
        [161, 102, 70],
        [110, 68, 48],
        [66, 40, 30],
    ] {
        out.push(c.map(|v: u8| space::srgb_decode(v as f64 / 255.0) * 0.92));
    }
    out
}

fn hsv(h: f64, s: f64, v: f64) -> [f64; 3] {
    let c = v * s;
    let hp = (h / 60.0).rem_euclid(6.0);
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    [r + m, g + m, b + m]
}

/// The chart as an image of scene-linear values, patches over a mid-grey
/// surround.
pub fn chart(patches: &[[f64; 3]]) -> RgbImage {
    let rows = patches.len().div_ceil(COLS);
    let w = MARGIN * 2 + COLS * PATCH + (COLS - 1) * GAP;
    let h = MARGIN * 2 + rows * PATCH + (rows - 1) * GAP;
    // Even dimensions keep every DNG consumer happy.
    let (w, h) = (w + w % 2, h + h % 2);
    let mut img = RgbImage::new(w, h);
    for px in img.data.iter_mut() {
        *px = [0.18, 0.18, 0.18];
    }
    for (i, p) in patches.iter().enumerate() {
        let (cx, cy) = (i % COLS, i / COLS);
        let x0 = MARGIN + cx * (PATCH + GAP);
        let y0 = MARGIN + cy * (PATCH + GAP);
        for y in y0..y0 + PATCH {
            for x in x0..x0 + PATCH {
                img.data[y * w + x] = p.map(|v| v as f32);
            }
        }
    }
    img
}

/// The chart as a linear DNG whose camera space is linear sRGB (D65), so
/// stored values are the scene values. The embedded matrix-only profile
/// leaves the reader its default tone curve, exactly as an engine DNG
/// does.
pub fn dng(img: &RgbImage) -> Vec<u8> {
    // ColorMatrix maps XYZ to camera; this camera *is* linear sRGB.
    let profile = hb_color::profile::CameraProfile::single(
        "HB Film Probe",
        21, // EXIF CalibrationIlluminant D65
        space::SRGB_FROM_XYZ_D65,
    );
    let shot = hb_engine::dng::ShotInfo {
        make: "HB".into(),
        model: "Film Probe".into(),
        orientation: 1,
        neutral: [1.0, 1.0, 1.0],
        iso: 100.0,
        shutter: 0.01,
        aperture: 4.0,
        focal: 45.0,
        ..Default::default()
    };
    hb_engine::dng::write_linear(
        img,
        &shot,
        &hb_engine::dng::EmbeddedProfile {
            profile: &profile,
            baseline_offset: 0.0,
        },
        hb_engine::dng::flat_thumb(),
    )
}

/// Mean linear value of each patch's centre in a rendered image of the
/// chart's exact size.
pub fn read(rendered: &RgbImage, count: usize) -> Result<Vec<[f64; 3]>> {
    let expect = chart(&vec![[0.0; 3]; count]);
    ensure!(
        (rendered.width, rendered.height) == (expect.width, expect.height),
        "rendered chart is {}x{}, expected {}x{}",
        rendered.width,
        rendered.height,
        expect.width,
        expect.height
    );
    let inset = 8usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let (cx, cy) = (i % COLS, i / COLS);
        let x0 = MARGIN + cx * (PATCH + GAP) + inset;
        let y0 = MARGIN + cy * (PATCH + GAP) + inset;
        let side = PATCH - 2 * inset;
        let mut acc = [0f64; 3];
        for y in y0..y0 + side {
            for x in x0..x0 + side {
                let p = rendered.at(x, y);
                for c in 0..3 {
                    acc[c] += p[c] as f64;
                }
            }
        }
        out.push(acc.map(|v| v / (side * side) as f64));
    }
    Ok(out)
}
