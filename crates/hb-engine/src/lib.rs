//! The Hasselblad 50 MP RAW engine.
//!
//! Decoding reuses `rawmakase-raw` (pinned to the app release this engine
//! targets); everything after the sensor data is this crate's: calibration
//! (`raw`), the camera's own metadata (`meta`), noise estimation (`noise`),
//! demosaicing (`demosaic`), false-color suppression (`falsecolor`),
//! highlight reconstruction (`highlights`), DNG output (`dng`) and the
//! full pipeline (`convert`). The GPU port lives in `gpu`.

pub mod convert;
pub mod demosaic;
pub mod dng;
pub mod falsecolor;
#[cfg(feature = "gpu")]
pub mod gpu;
pub mod highlights;
pub mod meta;
pub mod noise;
pub mod raw;
pub mod shading;

/// The engine, its version and its build, as converted DNGs name it:
/// "Hasselblad Engine 0.4.2 (d6d4f09)". `build.rs` makes the build's name.
pub const SOFTWARE: &str = concat!(
    "Hasselblad Engine ",
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("HB_ENGINE_BUILD"),
    ")"
);

/// A 2×2 Bayer pattern over absolute stored-sensor coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CfaPattern {
    /// Color at `(y % 2) * 2 + (x % 2)`: 0 red, 1 green, 2 blue.
    pat: [u8; 4],
    /// The same with the green sharing a row with blue as 3, for
    /// per-channel levels.
    pat4: [u8; 4],
}

impl CfaPattern {
    /// Builds the pattern from the visible-area filter and the visible
    /// area's origin in stored coordinates.
    pub fn new(visible_pattern: [u8; 4], left: usize, top: usize) -> Self {
        let mut pat = [0u8; 4];
        let mut pat4 = [0u8; 4];
        for y in 0..2 {
            for x in 0..2 {
                // Stored (x, y) sees the visible pattern at (x - left,
                // y - top); offsets agree modulo 2.
                let v = visible_pattern[((y + top) % 2) * 2 + (x + left) % 2];
                pat4[y * 2 + x] = v;
                pat[y * 2 + x] = if v == 3 { 1 } else { v };
            }
        }
        Self { pat, pat4 }
    }

    /// 0 red, 1 green, 2 blue at stored (x, y).
    #[inline(always)]
    pub fn color(&self, x: usize, y: usize) -> usize {
        self.pat[(y & 1) * 2 + (x & 1)] as usize
    }

    /// 0 red, 1 green, 2 blue, 3 second green at stored (x, y).
    #[inline(always)]
    pub fn channel4(&self, x: usize, y: usize) -> usize {
        self.pat4[(y & 1) * 2 + (x & 1)] as usize
    }

    /// The 2×2 colors row by row (CFAPattern tag bytes) seen from
    /// (left, top).
    pub fn pattern_at(&self, left: usize, top: usize) -> [u8; 4] {
        let mut out = [0u8; 4];
        for y in 0..2 {
            for x in 0..2 {
                out[y * 2 + x] = self.pat[((y + top) % 2) * 2 + (x + left) % 2];
            }
        }
        out
    }
}

/// Mirror-reflects `v` into `0..n` (reach must stay under `n - 1`).
#[inline(always)]
pub(crate) fn mirror(v: isize, n: usize) -> usize {
    let n = n as isize;
    let mut v = v;
    if v < 0 {
        v = -v;
    }
    if v >= n {
        v = 2 * n - 2 - v;
    }
    debug_assert!(v >= 0 && v < n);
    v as usize
}

/// An interleaved RGB image owned by the pipeline.
pub struct RgbImage {
    pub width: usize,
    pub height: usize,
    pub data: Vec<[f32; 3]>,
}

impl RgbImage {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![[0.0; 3]; width * height],
        }
    }
    #[inline(always)]
    pub fn at(&self, x: usize, y: usize) -> [f32; 3] {
        self.data[y * self.width + x]
    }
    /// A borrowed flat f32 view for metrics.
    pub fn flat(&self) -> &[f32] {
        let ptr = self.data.as_ptr() as *const f32;
        unsafe { std::slice::from_raw_parts(ptr, self.data.len() * 3) }
    }
    /// Crops to a rectangle.
    pub fn crop(&self, left: usize, top: usize, width: usize, height: usize) -> RgbImage {
        let mut out = RgbImage::new(width, height);
        for y in 0..height {
            let src = (top + y) * self.width + left;
            out.data[y * width..(y + 1) * width]
                .copy_from_slice(&self.data[src..src + width]);
        }
        out
    }
}

/// A borrowed mosaic with its pattern: what demosaics read.
#[derive(Clone, Copy)]
pub struct Mosaic<'a> {
    pub data: &'a [f32],
    pub width: usize,
    pub height: usize,
    pub cfa: CfaPattern,
}

impl<'a> Mosaic<'a> {
    #[inline(always)]
    pub fn get(&self, x: usize, y: usize) -> f32 {
        self.data[y * self.width + x]
    }
    /// Mirrored access for borders.
    #[inline(always)]
    pub fn get_m(&self, x: isize, y: isize) -> f32 {
        self.data[mirror(y, self.height) * self.width + mirror(x, self.width)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cfa_pattern_shifts_with_the_visible_origin() {
        // RGGB over the visible area starting at stored (48, 96): both
        // even, so stored (0, 0) is also red.
        let p = CfaPattern::new([0, 1, 1, 2], 48, 96);
        assert_eq!(p.color(0, 0), 0);
        assert_eq!(p.color(1, 0), 1);
        assert_eq!(p.color(0, 1), 1);
        assert_eq!(p.color(1, 1), 2);
        // An odd origin flips the phase.
        let q = CfaPattern::new([0, 1, 1, 2], 1, 0);
        assert_eq!(q.color(0, 0), 1);
        assert_eq!(q.color(1, 0), 0);
        // Second green sits on the blue row.
        let g2 = CfaPattern::new([0, 1, 3, 2], 0, 0);
        assert_eq!(g2.channel4(0, 1), 3);
        assert_eq!(g2.channel4(1, 0), 1);
        assert_eq!(g2.color(0, 1), 1);
        assert_eq!(g2.pattern_at(0, 1), [1, 2, 0, 1]);
    }

    #[test]
    fn mirror_reflects() {
        assert_eq!(mirror(-2, 10), 2);
        assert_eq!(mirror(0, 10), 0);
        assert_eq!(mirror(9, 10), 9);
        assert_eq!(mirror(11, 10), 7);
    }
}
