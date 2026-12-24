//! Loading a 3FR/FFF (or any Bayer RAW `rawmakase-raw` decodes) into the
//! engine's working form: a normalized mosaic with its pattern, levels,
//! white balance and camera matrix.

use crate::meta::{self, Meta};
use crate::{CfaPattern, Mosaic};
use anyhow::{Context, Result, bail};
use rawmakase_cancel::Cancel;
use rawmakase_raw::SensorData;

/// A decoded, normalized RAW ready for the pipeline.
pub struct RawImage {
    /// Stored sensor size (margins included).
    pub width: usize,
    pub height: usize,
    /// Visible area: left, top, width, height in stored coordinates.
    pub visible: [usize; 4],
    /// Normalized samples, `(raw − black) / (white − black)` per channel,
    /// negative noise kept.
    pub mosaic: Vec<f32>,
    pub cfa: CfaPattern,
    /// Normalized clip level per channel4 (r, g, b, g2): where this file's
    /// samples actually saturate.
    pub clip: [f32; 4],
    /// Raw-value clip per channel4, for masking before normalization.
    pub raw_clip: [u16; 4],
    /// As-shot white-balance multipliers, green 1.
    pub wb: [f32; 3],
    /// XYZ (D65) → camera, when known.
    pub cam_xyz: Option<[[f64; 3]; 3]>,
    /// RAWmakase's names.
    pub make: String,
    pub model: String,
    /// EXIF orientation code (1 upright).
    pub orientation: u16,
    pub meta: Meta,
    /// The sensor levels the normalization used: black per channel4 and
    /// white (RAWmakase's, i.e. Adobe's 96 % white for 3FR/FFF).
    pub black: [u32; 4],
    pub white: u32,
}

impl RawImage {
    pub fn mosaic_view(&self) -> Mosaic<'_> {
        Mosaic {
            data: &self.mosaic,
            width: self.width,
            height: self.height,
            cfa: self.cfa,
        }
    }

    /// The largest normalized clip over the channels, in white-balanced
    /// green units (clip levels scale with the multipliers).
    pub fn clip_balanced(&self) -> [f32; 3] {
        [
            self.clip[0] * self.wb[0],
            self.clip[1].min(self.clip[3]),
            self.clip[2] * self.wb[2],
        ]
    }
}

/// Opens and decodes `bytes` (a whole RAW file) into a [`RawImage`].
pub fn load(bytes: &[u8]) -> Result<RawImage> {
    let info = rawmakase_raw::open(bytes).context("open")?;
    if info.cfa.is_none() {
        bail!("{} {}: not a Bayer mosaic", info.make, info.model);
    }
    let cfa_info = info.cfa.clone().unwrap();
    if (cfa_info.rows, cfa_info.cols) != (2, 2) {
        bail!("only 2×2 Bayer is supported, got {}×{}", cfa_info.rows, cfa_info.cols);
    }
    let sensor = rawmakase_raw::decode(&info, bytes, Cancel::NEVER).context("decode")?;
    if sensor.channels != 1 {
        bail!("{} channels per pixel; expected a mosaic", sensor.channels);
    }
    let data = match &sensor.data {
        SensorData::U16(v) => v,
        SensorData::F32(_) => bail!("floating-point input is not a camera mosaic"),
    };
    let (w, h) = (sensor.width as usize, sensor.height as usize);
    if data.len() != w * h {
        bail!("sensor data length mismatch");
    }
    let [left, top, vis_w, vis_h] = sensor.area.map(|v| v as usize);
    let mut pattern = [0u8; 4];
    for y in 0..2 {
        for x in 0..2 {
            pattern[y * 2 + x] = cfa_info.color(y, x);
        }
    }
    let cfa = CfaPattern::new(pattern, left, top);

    let meta = meta::read(bytes).unwrap_or_default();

    // True saturation per channel: the top of each channel's histogram
    // when a plateau sits there, else the file's white level.
    let file_white = meta
        .white_level
        .unwrap_or_else(|| ((sensor.white as u64 * 100 + 48) / 96) as u32)
        .max(sensor.white);
    let mut top_counts = [[0u32; 4]; 4096];
    let probe_base = file_white.saturating_sub(4095);
    for y in (top..top + vis_h).step_by(3) {
        let row = &data[y * w..(y + 1) * w];
        for x in (left..left + vis_w).step_by(3) {
            let v = row[x] as u32;
            if v > probe_base {
                top_counts[(v - probe_base - 1) as usize][cfa.channel4(x, y)] += 1;
            }
        }
    }
    let mut raw_clip = [0u16; 4];
    let mut clip = [0f32; 4];
    for c in 0..4 {
        // The plateau: the highest value holding at least 32 sampled pixels.
        let found = (0..4096)
            .rev()
            .find(|&i| top_counts[i][c] >= 32)
            .map(|i| probe_base + i as u32 + 1);
        let sat = found.unwrap_or(file_white).min(file_white);
        let black = sensor.black[c];
        raw_clip[c] = sat.min(u16::MAX as u32) as u16;
        clip[c] = (sat.saturating_sub(black)) as f32 / (sensor.white - black).max(1) as f32;
    }

    // Normalize.
    let black = sensor.black;
    let white = sensor.white;
    let inv = [
        1.0 / (white - black[0]).max(1) as f32,
        1.0 / (white - black[1]).max(1) as f32,
        1.0 / (white - black[2]).max(1) as f32,
        1.0 / (white - black[3]).max(1) as f32,
    ];
    let mut mosaic = vec![0f32; w * h];
    use rayon::prelude::*;
    mosaic
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, out)| {
            let row = &data[y * w..(y + 1) * w];
            // The pattern repeats every two columns; resolve both.
            let c0 = cfa.channel4(0, y);
            let c1 = cfa.channel4(1, y);
            for (x, (o, v)) in out.iter_mut().zip(row).enumerate() {
                let c = if x & 1 == 0 { c0 } else { c1 };
                *o = (*v as f32 - black[c] as f32) * inv[c];
            }
        });

    let wb = if info.cam_mul[1] > 0.0 {
        [
            info.cam_mul[0] / info.cam_mul[1],
            1.0,
            info.cam_mul[2] / info.cam_mul[1],
        ]
    } else {
        [2.0, 1.0, 1.5]
    };

    let cam_xyz = (info.cam_xyz[0][0] != 0.0).then(|| {
        let m = info.cam_xyz;
        [
            [m[0][0] as f64, m[0][1] as f64, m[0][2] as f64],
            [m[1][0] as f64, m[1][1] as f64, m[1][2] as f64],
            [m[2][0] as f64, m[2][1] as f64, m[2][2] as f64],
        ]
    });

    let orientation = match info.flip {
        3 => 3,
        5 => 8,
        6 => 6,
        _ => 1,
    };

    Ok(RawImage {
        width: w,
        height: h,
        visible: [left, top, vis_w, vis_h],
        mosaic,
        cfa,
        clip,
        raw_clip,
        wb,
        cam_xyz,
        make: info.make,
        model: info.model,
        orientation,
        meta,
        black,
        white,
    })
}

/// Applies white balance to a copy of the mosaic (demosaics work on
/// balanced data, where gradients compare across colors).
pub fn balance(raw: &RawImage) -> Vec<f32> {
    use rayon::prelude::*;
    let mut out = raw.mosaic.clone();
    let (w, wb, cfa) = (raw.width, raw.wb, raw.cfa);
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let m0 = wb[cfa.color(0, y)];
        let m1 = wb[cfa.color(1, y)];
        for (x, v) in row.iter_mut().enumerate() {
            *v *= if x & 1 == 0 { m0 } else { m1 };
        }
    });
    out
}

/// Suppresses isolated hot (and dead) pixels on the mosaic in place: a
/// sample far outside its same-color neighborhood, whose cross-color
/// neighbors don't support an edge, becomes the neighborhood median.
/// Returns how many sites changed.
pub fn fix_hot_pixels(raw: &mut RawImage, sigma: &crate::noise::NoiseModel) -> usize {
    use rayon::prelude::*;
    let (w, h) = (raw.width, raw.height);
    let cfa = raw.cfa;
    let src = raw.mosaic.clone();
    let get = |x: isize, y: isize| src[crate::mirror(y, h) * w + crate::mirror(x, w)];
    let clip = raw.clip;
    let counts: usize = raw
        .mosaic
        .par_chunks_mut(w)
        .enumerate()
        .map(|(y, row)| {
            let mut n = 0;
            for x in 0..w {
                let v = row[x];
                let c = cfa.channel4(x, y);
                // Clipped highlights are not hot pixels.
                if v >= clip[c] * 0.98 {
                    continue;
                }
                let (xi, yi) = (x as isize, y as isize);
                let mut nb = [
                    get(xi - 2, yi),
                    get(xi + 2, yi),
                    get(xi, yi - 2),
                    get(xi, yi + 2),
                    get(xi - 2, yi - 2),
                    get(xi + 2, yi - 2),
                    get(xi - 2, yi + 2),
                    get(xi + 2, yi + 2),
                ];
                nb.sort_by(f32::total_cmp);
                let med = 0.5 * (nb[3] + nb[4]);
                let max_same = nb[7];
                let noise = sigma.sigma(c.min(2), med.max(0.0)) as f32;
                // A defect is isolated in every channel: real speculars
                // (sun glitter, point lights) bleed into the immediate
                // neighbors through the lens and microlenses.
                let mut max_any = f32::MIN;
                for dy in -1isize..=1 {
                    for dx in -1isize..=1 {
                        if (dx, dy) != (0, 0) {
                            max_any = max_any.max(get(xi + dx, yi + dy));
                        }
                    }
                }
                let far_above_same =
                    v > max_same * 1.5 + 6.0 * noise && v > med + 12.0 * noise;
                let isolated_everywhere = v > max_any * 1.6 + 6.0 * noise;
                if far_above_same && isolated_everywhere {
                    row[x] = med;
                    n += 1;
                }
            }
            n
        })
        .sum();
    counts
}
