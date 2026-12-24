//! The full pipeline: decode → calibrate → demosaic → suppress false
//! color → reconstruct highlights → linear DNG with an embedded profile.

use crate::demosaic::{self, Algo};
use crate::dng::{self, EmbeddedProfile, ShotInfo};
use crate::noise::{self, NoiseModel};
use crate::raw::{self, RawImage};
use crate::{Mosaic, RgbImage, falsecolor, highlights};
use anyhow::Result;
use hb_color::mat3;
use hb_color::profile::CameraProfile;

/// Which embedded look the DNG carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// The accuracy profile: matrix only, the reader's default curve.
    Reference,
    /// The pleasing default: tone curve plus the hue/sat table.
    Natural,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub algo: Algo,
    /// False-color suppression strength, 0 off.
    pub suppress: f32,
    /// Highlight reconstruction on.
    pub highlights: bool,
    /// Neutral pull for fully clipped areas (0 keeps the surround's tint).
    pub neutral_pull: f32,
    pub hot_pixels: bool,
    pub look: Look,
    /// Run the demosaic and suppression on the GPU when available.
    pub gpu: bool,
    /// A fitted per-lens shading map to divide out before demosaicing.
    pub shading: Option<crate::shading::Shading>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            algo: Algo::Lmmse,
            suppress: 1.0,
            highlights: true,
            neutral_pull: 0.35,
            hot_pixels: true,
            look: Look::Reference,
            gpu: false,
            shading: None,
        }
    }
}

pub struct Converted {
    /// Camera-space RGB over the visible area, no white balance baked.
    pub rgb: RgbImage,
    pub raw: RawImage,
    pub noise: NoiseModel,
    pub hot_fixed: usize,
    /// Timings in milliseconds: (decode, demosaic, suppress, highlights).
    pub times_ms: [f64; 4],
    pub used_gpu: bool,
}

/// The camera profile this file gets. The camera's own embedded matrix is
/// a per-body factory calibration (with a per-body channel balance in FFF
/// files), so it is preferred; Adobe's fleet matrix and the static X1D
/// value are the fallbacks.
pub fn profile_for(raw: &RawImage, look: Look) -> CameraProfile {
    let body_matrix = raw.meta.file_matrix.map(|m| {
        let mut eff = m;
        if let Some(ab) = raw.meta.analog_balance {
            for (row, g) in eff.iter_mut().zip(ab) {
                for v in row.iter_mut() {
                    *v *= g;
                }
            }
        }
        eff
    });
    let mut p = match body_matrix.or(raw.cam_xyz) {
        Some(m) => CameraProfile::single(
            "HB Reference",
            hb_color::space::ILLUMINANT_D65,
            m,
        ),
        None => hb_color::profile::x1d_reference(),
    };
    if look == Look::Natural {
        // The hue/sat table over the reader's default tone curve: an
        // embedded curve would *replace* that default, so the film-curve
        // side of the look waits for fitting against real Phocus exports.
        p.name = "HB Natural".into();
        p.hsv = Some(hb_color::look::natural_hsv());
    }
    p
}

/// Runs the pipeline over decoded bytes.
pub fn convert(bytes: &[u8], options: &Options) -> Result<Converted> {
    let t0 = std::time::Instant::now();
    let mut raw = raw::load(bytes)?;
    if let Some(shading) = &options.shading {
        crate::shading::apply(&mut raw, shading);
    }
    let noise = noise::estimate(&raw.mosaic_view(), raw.visible, raw.clip);
    let hot_fixed = if options.hot_pixels {
        raw::fix_hot_pixels(&mut raw, &noise)
    } else {
        0
    };
    let t_decode = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = std::time::Instant::now();
    let balanced = raw::balance(&raw);
    let m = Mosaic {
        data: &balanced,
        width: raw.width,
        height: raw.height,
        cfa: raw.cfa,
    };
    #[allow(unused_mut)]
    let mut used_gpu = false;
    #[cfg(feature = "gpu")]
    let mut img = if options.gpu {
        // Demosaic and suppression together, one submission per strip.
        match crate::gpu::demosaic_with(&m, options.algo, &noise, options.suppress) {
            Ok(img) => {
                used_gpu = true;
                img
            }
            Err(e) => {
                eprintln!("GPU unavailable ({e}); falling back to CPU");
                demosaic::run(options.algo, &m, &noise)
            }
        }
    } else {
        demosaic::run(options.algo, &m, &noise)
    };
    #[cfg(not(feature = "gpu"))]
    let mut img = demosaic::run(options.algo, &m, &noise);
    let t_demosaic = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = std::time::Instant::now();
    if !used_gpu {
        falsecolor::suppress(&mut img, &noise, options.suppress);
    }
    let t_suppress = t2.elapsed().as_secs_f64() * 1000.0;

    let t3 = std::time::Instant::now();
    if options.highlights {
        highlights::run(&raw, &mut img, options.neutral_pull);
    }
    let t_highlights = t3.elapsed().as_secs_f64() * 1000.0;

    // Crop to visible and take white balance back out: the DNG stores
    // camera space and carries AsShotNeutral.
    let [l, t, w, h] = raw.visible;
    let mut rgb = img.crop(l, t, w, h);
    let inv = [1.0 / raw.wb[0], 1.0, 1.0 / raw.wb[2]];
    for px in rgb.data.iter_mut() {
        px[0] *= inv[0];
        px[2] *= inv[2];
    }

    Ok(Converted {
        rgb,
        raw,
        noise,
        hot_fixed,
        times_ms: [t_decode, t_demosaic, t_suppress, t_highlights],
        used_gpu,
    })
}

/// A small sRGB thumbnail of the converted image.
pub fn thumbnail(c: &Converted, long_edge: usize) -> (Vec<u8>, usize, usize) {
    let (w, h) = (c.rgb.width, c.rgb.height);
    let scale = (w.max(h) as f32 / long_edge as f32).max(1.0);
    let (tw, th) = (
        ((w as f32 / scale) as usize).max(1),
        ((h as f32 / scale) as usize).max(1),
    );
    let profile = profile_for(&c.raw, Look::Reference);
    let neutral = [
        1.0 / c.raw.wb[0] as f64,
        1.0,
        1.0 / c.raw.wb[2] as f64,
    ];
    let m = profile.cam_to_srgb(&neutral);
    let mut out = vec![0u8; tw * th * 3];
    for y in 0..th {
        for x in 0..tw {
            let sx = (x as f32 * scale) as usize;
            let sy = (y as f32 * scale) as usize;
            let px = c.rgb.at(sx.min(w - 1), sy.min(h - 1));
            let srgb = hb_color::metrics::to_srgb8(px, &m, 1.0);
            out[(y * tw + x) * 3..][..3].copy_from_slice(&srgb);
        }
    }
    (out, tw, th)
}

/// Converts and writes the linear DNG bytes.
pub fn convert_to_dng(bytes: &[u8], options: &Options) -> Result<(Vec<u8>, Converted)> {
    let c = convert(bytes, options)?;
    let profile = profile_for(&c.raw, options.look);
    let neutral = [
        1.0 / c.raw.wb[0] as f64,
        1.0,
        1.0 / c.raw.wb[2] as f64,
    ];
    let shot = ShotInfo {
        make: c.raw.make.clone(),
        model: c.raw.model.clone(),
        orientation: c.raw.orientation,
        neutral,
        iso: c.raw.meta.iso,
        shutter: c.raw.meta.shutter,
        aperture: c.raw.meta.aperture,
        focal: c.raw.meta.focal,
        date_time: c.raw.meta.date_time.clone(),
    };
    let thumb = thumbnail(&c, 256);
    let dng = dng::write_linear(
        &c.rgb,
        &shot,
        &EmbeddedProfile {
            profile: &profile,
            baseline_offset: 0.0,
        },
        thumb,
    );
    Ok((dng, c))
}

/// The shot info of a raw, for harness DNGs.
pub fn shot_info(raw: &RawImage) -> ShotInfo {
    ShotInfo {
        make: raw.make.clone(),
        model: raw.model.clone(),
        orientation: raw.orientation,
        neutral: [1.0 / raw.wb[0] as f64, 1.0, 1.0 / raw.wb[2] as f64],
        iso: raw.meta.iso,
        shutter: raw.meta.shutter,
        aperture: raw.meta.aperture,
        focal: raw.meta.focal,
        date_time: raw.meta.date_time.clone(),
    }
}

/// The camera→XYZ(D65) rendering matrix for scoring, from the raw's
/// matrix and as-shot neutral.
pub fn scoring_matrix(raw: &RawImage) -> [[f64; 3]; 3] {
    let p = profile_for(raw, Look::Reference);
    let neutral = [1.0 / raw.wb[0] as f64, 1.0, 1.0 / raw.wb[2] as f64];
    p.cam_to_xyz_d65(&neutral)
}

/// The same matrix for white-balanced data: scoring works on balanced
/// images, so fold the balance into the matrix.
pub fn scoring_matrix_balanced(raw: &RawImage) -> [[f64; 3]; 3] {
    let m = scoring_matrix(raw);
    let n = [1.0 / raw.wb[0] as f64, 1.0, 1.0 / raw.wb[2] as f64];
    mat3::scale_cols(&m, &n)
}
