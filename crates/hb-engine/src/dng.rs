//! A small DNG writer for the engine's two outputs:
//!
//! - **Linear DNG** (the product): demosaiced camera RGB as half floats,
//!   deflate-compressed with the floating-point predictor, WhiteLevel 16
//!   and BaselineExposure +4 so reconstructed highlights up to 16× diffuse
//!   white survive the reader's 0–1 clamp as headroom, an embedded camera
//!   profile, and a thumbnail.
//! - **Bayer DNG** (the harness): a mosaic as plain 16-bit samples, so the
//!   same sensor data can be rendered by RAWmakase or Lightroom through
//!   *their* demosaic for side-by-side scoring.
//!
//! Both are verified by round-tripping through `rawmakase-raw`'s own DNG
//! reader in this module's tests.

use crate::RgbImage;
use half::f16;
use hb_color::profile::CameraProfile;
use rayon::prelude::*;

/// How many stops above diffuse white the linear DNG keeps.
pub const HEADROOM_STOPS: f64 = 4.0;
const WHITE_LEVEL: u32 = 16; // 2^HEADROOM_STOPS

const T_BYTE: u16 = 1;
const T_ASCII: u16 = 2;
const T_SHORT: u16 = 3;
const T_LONG: u16 = 4;
const T_RATIONAL: u16 = 5;
const T_UNDEFINED: u16 = 7;
const T_SRATIONAL: u16 = 10;
const T_FLOAT: u16 = 11;

struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    payload: Vec<u8>,
}

fn e_u16s(tag: u16, v: &[u16]) -> Entry {
    Entry {
        tag,
        typ: T_SHORT,
        count: v.len() as u32,
        payload: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
    }
}
fn e_u32s(tag: u16, v: &[u32]) -> Entry {
    Entry {
        tag,
        typ: T_LONG,
        count: v.len() as u32,
        payload: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
    }
}
fn e_ascii(tag: u16, s: &str) -> Entry {
    let mut payload: Vec<u8> = s.bytes().filter(|b| *b != 0).collect();
    payload.push(0);
    Entry {
        tag,
        typ: T_ASCII,
        count: payload.len() as u32,
        payload,
    }
}
fn e_bytes(tag: u16, typ: u16, v: &[u8]) -> Entry {
    Entry {
        tag,
        typ,
        count: v.len() as u32,
        payload: v.to_vec(),
    }
}
fn e_rationals(tag: u16, v: &[(u32, u32)]) -> Entry {
    Entry {
        tag,
        typ: T_RATIONAL,
        count: v.len() as u32,
        payload: v
            .iter()
            .flat_map(|(n, d)| [n.to_le_bytes(), d.to_le_bytes()].concat())
            .collect(),
    }
}
fn e_srationals(tag: u16, v: &[(i32, i32)]) -> Entry {
    Entry {
        tag,
        typ: T_SRATIONAL,
        count: v.len() as u32,
        payload: v
            .iter()
            .flat_map(|(n, d)| [n.to_le_bytes(), d.to_le_bytes()].concat())
            .collect(),
    }
}
fn e_floats(tag: u16, v: &[f32]) -> Entry {
    Entry {
        tag,
        typ: T_FLOAT,
        count: v.len() as u32,
        payload: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
    }
}
fn rational_of(v: f64) -> (u32, u32) {
    let d = 1_000_000u32;
    (((v.max(0.0) * d as f64).round() as u32).max(0), d)
}
fn srational_of(v: f64) -> (i32, i32) {
    let d = 1_000_000i32;
    ((v * d as f64).round() as i32, d)
}

/// What the writer needs to describe the source shot.
pub struct ShotInfo {
    pub make: String,
    pub model: String,
    /// EXIF orientation (1 upright).
    pub orientation: u16,
    /// AsShotNeutral, camera response to the shot's white, green = 1.
    pub neutral: [f64; 3],
    pub iso: f64,
    pub shutter: f64,
    pub aperture: f64,
    pub focal: f64,
    pub date_time: String,
}

/// The profile payload embedded into the DNG.
pub struct EmbeddedProfile<'a> {
    pub profile: &'a CameraProfile,
    /// Extra BaselineExposure beyond the headroom shift (a camera's own
    /// baseline), in EV.
    pub baseline_offset: f64,
}

fn matrix_entry(tag: u16, m: &[[f64; 3]; 3]) -> Entry {
    let v: Vec<(i32, i32)> = m
        .iter()
        .flatten()
        .map(|v| ((v * 10000.0).round() as i32, 10000))
        .collect();
    e_srationals(tag, &v)
}

/// The ForwardMatrix for a calibration: white-balanced camera → XYZ (D50),
/// built so the calibration illuminant's neutral lands exactly on D50.
fn forward_matrix(xyz_to_cam: &[[f64; 3]; 3], illuminant: u16) -> Option<[[f64; 3]; 3]> {
    use hb_color::{mat3, space};
    let inv = mat3::inv(xyz_to_cam)?;
    let white = space::illuminant_white(illuminant);
    let neutral = mat3::mul_vec(xyz_to_cam, &white);
    let adapt = space::bradford(&white, &space::WP_D50);
    // FM = CAT · CM⁻¹ · diag(neutral): FM · (1,1,1) = CAT · white = D50.
    Some(mat3::mul(&adapt, &mat3::scale_cols(&inv, &neutral)))
}

fn profile_entries(p: &CameraProfile) -> Vec<Entry> {
    let mut out = Vec::new();
    out.push(matrix_entry(50721, &p.matrix1)); // ColorMatrix1
    out.push(e_u16s(50778, &[p.illuminant1])); // CalibrationIlluminant1
    if let Some(fm) = forward_matrix(&p.matrix1, p.illuminant1) {
        out.push(matrix_entry(50964, &fm)); // ForwardMatrix1
    }
    if let (Some(m2), Some(i2)) = (&p.matrix2, p.illuminant2) {
        out.push(matrix_entry(50722, m2)); // ColorMatrix2
        out.push(e_u16s(50779, &[i2])); // CalibrationIlluminant2
        if let Some(fm) = forward_matrix(m2, i2) {
            out.push(matrix_entry(50965, &fm)); // ForwardMatrix2
        }
    }
    out.push(e_ascii(50936, &p.name)); // ProfileName
    out.push(e_u32s(50941, &[0])); // ProfileEmbedPolicy: allow copying
    out.push(e_ascii(
        50942,
        "Hasselblad engine for RAWmakase, MIT license",
    ));
    if !p.tone_curve.is_empty() {
        let pts: Vec<f32> = p.tone_curve.iter().flat_map(|(x, y)| [*x, *y]).collect();
        out.push(e_floats(50940, &pts)); // ProfileToneCurve
    }
    if let Some(hsv) = &p.hsv {
        out.push(e_u32s(
            50937,
            &[hsv.hue_div as u32, hsv.sat_div as u32, hsv.val_div as u32],
        ));
        let data: Vec<f32> = hsv.entries.iter().flatten().copied().collect();
        out.push(e_floats(50938, &data)); // ProfileHueSatMapData1
        out.push(e_u32s(51107, &[0])); // linear encoding
    }
    out
}

/// TechNote 3 floating-point predictor (as DNG readers undo it): per row,
/// bytes are split into planes, most significant first, then differenced
/// against the byte `samples-per-pixel` positions back.
fn fp_predict_row(values: &[u16], spp: usize) -> Vec<u8> {
    let n = values.len();
    let mut bytes = vec![0u8; n * 2];
    for (i, v) in values.iter().enumerate() {
        let be = v.to_be_bytes();
        bytes[i] = be[0];
        bytes[n + i] = be[1];
    }
    for i in (spp..bytes.len()).rev() {
        bytes[i] = bytes[i].wrapping_sub(bytes[i - spp]);
    }
    bytes
}

struct Block {
    bytes: Vec<u8>,
}

/// Lays out IFD0 → SubIFD (raw) → EXIF → heap → blocks and serializes.
fn assemble(
    mut ifd0: Vec<Entry>,
    mut sub: Vec<Entry>,
    mut exif: Vec<Entry>,
    thumb: Block,
    strips: Vec<Block>,
    sub_strip_tag_bytes: usize,
) -> Vec<u8> {
    // Placeholder strip-offset entries sized now, patched after layout.
    ifd0.push(e_u32s(273, &[0]));
    ifd0.push(e_u32s(279, &[thumb.bytes.len() as u32]));
    ifd0.push(e_u32s(330, &[0]));
    ifd0.push(e_u32s(34665, &[0]));
    let strip_counts: Vec<u32> = strips.iter().map(|s| s.bytes.len() as u32).collect();
    sub.push(e_u32s(273, &vec![0u32; strips.len()]));
    sub.push(e_u32s(279, &strip_counts));
    let _ = sub_strip_tag_bytes;

    ifd0.sort_by_key(|e| e.tag);
    sub.sort_by_key(|e| e.tag);
    exif.sort_by_key(|e| e.tag);

    let table = |n: usize| 2 + 12 * n + 4;
    let ifd0_off = 8usize;
    let sub_off = ifd0_off + table(ifd0.len());
    let exif_off = sub_off + table(sub.len());
    let mut heap_off = exif_off + table(exif.len());
    if heap_off % 2 == 1 {
        heap_off += 1;
    }
    // Heap layout.
    let mut heap_size = 0usize;
    let mut offsets: Vec<Vec<Option<u32>>> = Vec::new();
    for ifd in [&ifd0, &sub, &exif] {
        let mut offs = Vec::new();
        for e in ifd.iter() {
            if e.payload.len() > 4 {
                let at = heap_off + heap_size;
                offs.push(Some(at as u32));
                heap_size += e.payload.len() + e.payload.len() % 2;
            } else {
                offs.push(None);
            }
        }
        offsets.push(offs);
    }
    let mut blocks_off = heap_off + heap_size;
    if blocks_off % 2 == 1 {
        blocks_off += 1;
    }
    // Block offsets: thumbnail first, then raw strips.
    let thumb_off = blocks_off as u32;
    let mut strip_offs = Vec::with_capacity(strips.len());
    let mut cursor = blocks_off + thumb.bytes.len() + thumb.bytes.len() % 2;
    for s in &strips {
        strip_offs.push(cursor as u32);
        cursor += s.bytes.len() + s.bytes.len() % 2;
    }
    // Patch the pointer entries.
    for e in ifd0.iter_mut() {
        match e.tag {
            273 => e.payload = thumb_off.to_le_bytes().to_vec(),
            330 => e.payload = (sub_off as u32).to_le_bytes().to_vec(),
            34665 => e.payload = (exif_off as u32).to_le_bytes().to_vec(),
            _ => {}
        }
    }
    for e in sub.iter_mut() {
        if e.tag == 273 {
            e.payload = strip_offs.iter().flat_map(|o| o.to_le_bytes()).collect();
        }
    }

    // Serialize.
    let mut out = Vec::with_capacity(cursor);
    out.extend_from_slice(b"II*\0");
    out.extend_from_slice(&(ifd0_off as u32).to_le_bytes());
    let mut heap: Vec<u8> = Vec::with_capacity(heap_size);
    for (ifd, offs) in [&ifd0, &sub, &exif].into_iter().zip(&offsets) {
        out.extend_from_slice(&(ifd.len() as u16).to_le_bytes());
        for (e, off) in ifd.iter().zip(offs) {
            out.extend_from_slice(&e.tag.to_le_bytes());
            out.extend_from_slice(&e.typ.to_le_bytes());
            out.extend_from_slice(&e.count.to_le_bytes());
            match off {
                Some(o) => out.extend_from_slice(&o.to_le_bytes()),
                None => {
                    let mut four = [0u8; 4];
                    four[..e.payload.len()].copy_from_slice(&e.payload);
                    out.extend_from_slice(&four);
                }
            }
            if off.is_some() {
                heap.extend_from_slice(&e.payload);
                if e.payload.len() % 2 == 1 {
                    heap.push(0);
                }
            }
        }
        out.extend_from_slice(&0u32.to_le_bytes()); // next IFD
    }
    while out.len() < heap_off {
        out.push(0);
    }
    out.extend_from_slice(&heap);
    while out.len() < blocks_off {
        out.push(0);
    }
    out.extend_from_slice(&thumb.bytes);
    if thumb.bytes.len() % 2 == 1 {
        out.push(0);
    }
    for s in strips {
        out.extend_from_slice(&s.bytes);
        if s.bytes.len() % 2 == 1 {
            out.push(0);
        }
    }
    out
}

fn common_ifd0(shot: &ShotInfo, thumb: &(Vec<u8>, usize, usize)) -> Vec<Entry> {
    vec![
        e_u32s(254, &[1]), // reduced-resolution preview
        e_u32s(256, &[thumb.1 as u32]),
        e_u32s(257, &[thumb.2 as u32]),
        e_u16s(258, &[8, 8, 8]),
        e_u16s(259, &[1]),
        e_u16s(262, &[2]), // RGB
        e_ascii(271, &shot.make),
        e_ascii(272, &shot.model),
        e_u16s(274, &[shot.orientation.max(1)]),
        e_u16s(277, &[3]),
        e_u32s(278, &[thumb.2 as u32]),
        e_u16s(284, &[1]),
        e_ascii(305, "hb-engine 0.1"),
        e_bytes(50706, T_BYTE, &[1, 4, 0, 0]), // DNGVersion
        e_bytes(50707, T_BYTE, &[1, 4, 0, 0]), // DNGBackwardVersion
        e_ascii(50708, &format!("{} {}", shot.make, shot.model)),
        e_rationals(
            50728,
            &[
                rational_of(shot.neutral[0]),
                rational_of(shot.neutral[1]),
                rational_of(shot.neutral[2]),
            ],
        ),
    ]
}

fn exif_entries(shot: &ShotInfo) -> Vec<Entry> {
    let mut exif = vec![e_bytes(36864, T_UNDEFINED, b"0230")];
    if shot.shutter > 0.0 {
        exif.push(e_rationals(33434, &[rational_of(shot.shutter)]));
    }
    if shot.aperture > 0.0 {
        exif.push(e_rationals(33437, &[rational_of(shot.aperture)]));
    }
    if shot.iso > 0.0 {
        exif.push(e_u16s(34855, &[shot.iso.min(65535.0) as u16]));
    }
    if !shot.date_time.is_empty() {
        exif.push(e_ascii(36867, &shot.date_time));
    }
    if shot.focal > 0.0 {
        exif.push(e_rationals(37386, &[rational_of(shot.focal)]));
    }
    exif
}

/// Writes the linear camera-RGB DNG. `rgb` is camera space (no white
/// balance baked in), 1.0 = the source's white level scale; values above 1
/// are kept as headroom up to 16.
pub fn write_linear(
    rgb: &RgbImage,
    shot: &ShotInfo,
    profile: &EmbeddedProfile,
    thumb: (Vec<u8>, usize, usize),
) -> Vec<u8> {
    let (w, h) = (rgb.width, rgb.height);
    let rows_per_strip = 256usize;
    let strips: Vec<Block> = (0..h.div_ceil(rows_per_strip))
        .into_par_iter()
        .map(|s| {
            let y0 = s * rows_per_strip;
            let y1 = (y0 + rows_per_strip).min(h);
            let mut raw = Vec::with_capacity((y1 - y0) * w * 6);
            let mut row_vals = vec![0u16; w * 3];
            for y in y0..y1 {
                for (x, px) in rgb.data[y * w..(y + 1) * w].iter().enumerate() {
                    for c in 0..3 {
                        // Stored on the 0..WHITE_LEVEL scale; the reader
                        // divides by WhiteLevel itself.
                        let v = px[c].clamp(0.0, WHITE_LEVEL as f32);
                        row_vals[x * 3 + c] = f16::from_f32(v).to_bits();
                    }
                }
                raw.extend_from_slice(&fp_predict_row(&row_vals, 3));
            }
            Block {
                bytes: miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6),
            }
        })
        .collect();

    let mut ifd0 = common_ifd0(shot, &thumb);
    ifd0.push(e_srationals(
        50730,
        &[srational_of(HEADROOM_STOPS + profile.baseline_offset)],
    ));
    ifd0.extend(profile_entries(profile.profile));

    let sub = vec![
        e_u32s(254, &[0]),
        e_u32s(256, &[w as u32]),
        e_u32s(257, &[h as u32]),
        e_u16s(258, &[16, 16, 16]),
        e_u16s(259, &[8]), // deflate
        e_u16s(262, &[34892]), // LinearRaw
        e_u16s(277, &[3]),
        e_u32s(278, &[rows_per_strip as u32]),
        e_u16s(284, &[1]),
        e_u16s(317, &[3]), // floating-point predictor
        e_u16s(339, &[3, 3, 3]), // IEEE float samples
        e_u32s(50717, &[WHITE_LEVEL, WHITE_LEVEL, WHITE_LEVEL]),
    ];

    assemble(
        ifd0,
        sub,
        exif_entries(shot),
        Block { bytes: thumb.0 },
        strips,
        0,
    )
}

/// Writes a Bayer DNG of normalized mosaic samples (the harness's probe):
/// samples are scaled to 16-bit with BlackLevel 0, so RAWmakase and
/// Lightroom demosaic exactly the data our engine saw.
pub fn write_bayer(
    mosaic: &[f32],
    width: usize,
    height: usize,
    pattern: [u8; 4],
    shot: &ShotInfo,
    cam_xyz_d65: &[[f64; 3]; 3],
    thumb: (Vec<u8>, usize, usize),
) -> Vec<u8> {
    assert_eq!(mosaic.len(), width * height);
    let scale = 60000.0f32;
    let rows_per_strip = 512usize;
    let strips: Vec<Block> = (0..height.div_ceil(rows_per_strip))
        .map(|s| {
            let y0 = s * rows_per_strip;
            let y1 = (y0 + rows_per_strip).min(height);
            let mut bytes = Vec::with_capacity((y1 - y0) * width * 2);
            for v in &mosaic[y0 * width..y1 * width] {
                bytes.extend_from_slice(
                    &(((v * scale).round()).clamp(0.0, 65535.0) as u16).to_le_bytes(),
                );
            }
            Block { bytes }
        })
        .collect();

    let mut ifd0 = common_ifd0(shot, &thumb);
    let m: Vec<(i32, i32)> = cam_xyz_d65
        .iter()
        .flatten()
        .map(|v| ((v * 10000.0).round() as i32, 10000))
        .collect();
    ifd0.push(e_srationals(50721, &m));
    ifd0.push(e_u16s(50778, &[hb_color::space::ILLUMINANT_D65]));

    let sub = vec![
        e_u32s(254, &[0]),
        e_u32s(256, &[width as u32]),
        e_u32s(257, &[height as u32]),
        e_u16s(258, &[16]),
        e_u16s(259, &[1]),
        e_u16s(262, &[32803]), // CFA
        e_u16s(277, &[1]),
        e_u32s(278, &[rows_per_strip as u32]),
        e_u16s(284, &[1]),
        e_u16s(33421, &[2, 2]),
        e_bytes(33422, T_BYTE, &pattern),
        e_bytes(50710, T_BYTE, &[0, 1, 2]), // CFAPlaneColor
        e_u16s(50711, &[1]),                // CFALayout
        e_rationals(50714, &[(0, 1)]),      // BlackLevel
        e_u32s(50717, &[scale as u32]),     // WhiteLevel
    ];

    assemble(
        ifd0,
        sub,
        exif_entries(shot),
        Block { bytes: thumb.0 },
        strips,
        0,
    )
}

/// A neutral gray thumbnail when the caller has none.
pub fn flat_thumb() -> (Vec<u8>, usize, usize) {
    let (w, h) = (16usize, 12usize);
    (vec![128u8; w * h * 3], w, h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hb_color::profile;
    use rawmakase_cancel::Cancel;
    use rawmakase_raw::SensorData;

    fn shot() -> ShotInfo {
        ShotInfo {
            make: "Hasselblad".into(),
            model: "X1D".into(),
            orientation: 1,
            neutral: [0.63542, 1.0, 0.38677],
            iso: 100.0,
            shutter: 0.01,
            aperture: 4.0,
            focal: 45.0,
            date_time: "2026:01:01 12:00:00".into(),
        }
    }

    /// The linear DNG round-trips through RAWmakase's own reader: size,
    /// white balance, and every sample within half-float tolerance of
    /// `value / WHITE_LEVEL`.
    #[test]
    fn linear_dng_round_trips_through_rawmakase() {
        let (w, h) = (64usize, 40usize);
        let mut rgb = RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let t = (x + y * w) as f32 / (w * h) as f32;
                // Include headroom values above 1 and tiny shadows.
                rgb.data[y * w + x] = [t * 3.0, 0.001 + t, (1.0 - t) * 0.5];
            }
        }
        let p = profile::x1d_reference();
        let bytes = write_linear(
            &rgb,
            &shot(),
            &EmbeddedProfile {
                profile: &p,
                baseline_offset: 0.0,
            },
            flat_thumb(),
        );
        let info = rawmakase_raw::open(&bytes).expect("open");
        assert_eq!((info.raw_width, info.raw_height), (w as u32, h as u32));
        assert!(info.cfa.is_none());
        let n = info.cam_mul;
        assert!((n[0] / n[1] - 1.0 / 0.63542).abs() / (n[0] / n[1]) < 1e-3);
        let sensor = rawmakase_raw::decode(&info, &bytes, Cancel::NEVER).expect("decode");
        assert_eq!(sensor.channels, 3);
        let SensorData::F32(samples) = &sensor.data else {
            panic!("expected float samples");
        };
        for y in 0..h {
            for x in 0..w {
                let want = rgb.data[y * w + x];
                for c in 0..3 {
                    let got = samples[(y * w + x) * 3 + c];
                    // The reader scales to 0..1 against its white level.
                    let expect = (want[c] / WHITE_LEVEL as f32).clamp(0.0, 1.0);
                    assert!(
                        (got - expect).abs() <= expect * 2e-3 + 1e-6,
                        "({x},{y},{c}): {got} vs {expect}"
                    );
                }
            }
        }
    }

    /// The Bayer DNG round-trips: pattern, levels and samples.
    #[test]
    fn bayer_dng_round_trips_through_rawmakase() {
        let (w, h) = (48usize, 32usize);
        let mosaic: Vec<f32> = (0..w * h).map(|i| (i % 251) as f32 / 251.0).collect();
        let bytes = write_bayer(
            &mosaic,
            w,
            h,
            [0, 1, 1, 2],
            &shot(),
            &profile::X1D_XYZ_TO_CAM_D65,
            flat_thumb(),
        );
        let info = rawmakase_raw::open(&bytes).expect("open");
        let cfa = info.cfa.clone().expect("cfa");
        assert_eq!(cfa.color(0, 0), 0);
        assert_eq!(cfa.color(0, 1), 1);
        let sensor = rawmakase_raw::decode(&info, &bytes, Cancel::NEVER).expect("decode");
        assert_eq!(sensor.channels, 1);
        assert_eq!(sensor.white, 60000);
        let SensorData::U16(samples) = &sensor.data else {
            panic!("expected u16");
        };
        for (i, v) in samples.iter().enumerate() {
            let want = (mosaic[i] * 60000.0).round() as u16;
            assert_eq!(*v, want, "sample {i}");
        }
    }
}
