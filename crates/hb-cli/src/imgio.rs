//! PNG crops and 16-bit TIFF reading for the harness.

use anyhow::{Context, Result};
use hb_color::mat3::Mat3;
use hb_engine::RgbImage;
use std::path::Path;

/// Saves a camera/working-space region as an 8-bit sRGB PNG through a
/// rendering matrix.
pub fn save_crop_png(
    img: &RgbImage,
    m: &Mat3,
    exposure: f64,
    rect: [usize; 4],
    path: &Path,
) -> Result<()> {
    let [x0, y0, w, h] = rect;
    let mut buf = image::RgbImage::new(w as u32, h as u32);
    for y in 0..h {
        for x in 0..w {
            let px = img.at(
                (x0 + x).min(img.width - 1),
                (y0 + y).min(img.height - 1),
            );
            let srgb = hb_color::metrics::to_srgb8(px, m, exposure);
            buf.put_pixel(x as u32, y as u32, image::Rgb(srgb));
        }
    }
    buf.save(path).with_context(|| path.display().to_string())?;
    Ok(())
}

/// Loads any image as linear RGB f32 (sRGB decoded), for comparing
/// renders.
pub fn load_linear(path: &Path) -> Result<RgbImage> {
    let img = image::open(path).with_context(|| path.display().to_string())?;
    let rgb16 = img.into_rgb16();
    let (w, h) = (rgb16.width() as usize, rgb16.height() as usize);
    let mut out = RgbImage::new(w, h);
    for (i, px) in rgb16.pixels().enumerate() {
        for c in 0..3 {
            out.data[i][c] =
                hb_color::space::srgb_decode(px.0[c] as f64 / 65535.0) as f32;
        }
    }
    Ok(out)
}
