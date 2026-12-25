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

use crate::meta::{RawEntry, SOFTWARE, SourceTags};
use crate::RgbImage;
use half::f16;
use hb_color::profile::CameraProfile;
use rayon::prelude::*;
use std::collections::BTreeMap;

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

const MAKER_NOTE: u16 = 37500;
const EXIF_VERSION: &[u8; 4] = b"0230";
/// CameraFirmware, from EXIF 3.0.
const CAMERA_FIRMWARE: u16 = 42041;

struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    payload: Vec<u8>,
}

impl From<&RawEntry> for Entry {
    fn from(e: &RawEntry) -> Self {
        Entry {
            tag: e.tag,
            typ: e.typ,
            count: e.count,
            payload: e.data.clone(),
        }
    }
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
#[derive(Clone, Debug, Default)]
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
    pub lens: String,
    /// The source file's own metadata, carried over as it is. The fields
    /// above stand in where it has no tag of its own.
    pub source: SourceTags,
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

/// The bytes of a directory's table: the count, the entries, the next IFD.
fn table_size(entries: usize) -> usize {
    2 + 12 * entries + 4
}

/// A directory with its out-of-line values right behind it, for a place
/// `at` bytes into the file. Its length doesn't depend on `at`.
fn directory_at(entries: &[Entry], at: usize) -> Vec<u8> {
    let mut table = (entries.len() as u16).to_le_bytes().to_vec();
    let mut heap: Vec<u8> = Vec::new();
    for e in entries {
        table.extend_from_slice(&e.tag.to_le_bytes());
        table.extend_from_slice(&e.typ.to_le_bytes());
        table.extend_from_slice(&e.count.to_le_bytes());
        if e.payload.len() > 4 {
            let value = at + table_size(entries.len()) + heap.len();
            table.extend_from_slice(&(value as u32).to_le_bytes());
            heap.extend_from_slice(&e.payload);
            if heap.len() % 2 == 1 {
                heap.push(0);
            }
        } else {
            let mut four = [0u8; 4];
            four[..e.payload.len()].copy_from_slice(&e.payload);
            table.extend_from_slice(&four);
        }
    }
    table.extend_from_slice(&0u32.to_le_bytes()); // next IFD
    table.extend_from_slice(&heap);
    table
}

/// Lays out IFD0 → SubIFD (raw) → EXIF → GPS → interoperability → heap →
/// blocks and serializes. The last two directories, and the maker note in
/// the EXIF's heap, are there when `source` has them.
fn assemble(
    mut ifd0: Vec<Entry>,
    mut sub: Vec<Entry>,
    mut exif: Vec<Entry>,
    source: &SourceTags,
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
    let mut gps: Vec<Entry> = source.gps.iter().map(Entry::from).collect();
    let mut interop: Vec<Entry> = source.interop.iter().map(Entry::from).collect();
    let mut maker: Vec<Entry> = source.maker.iter().map(Entry::from).collect();
    if !gps.is_empty() {
        ifd0.push(e_u32s(34853, &[0]));
    }
    if !interop.is_empty() {
        exif.push(e_u32s(40965, &[0]));
    }
    maker.sort_by_key(|e| e.tag);
    if !maker.is_empty() {
        // Sized now, written once its place is known.
        exif.push(e_bytes(MAKER_NOTE, T_UNDEFINED, &directory_at(&maker, 0)));
    }

    ifd0.sort_by_key(|e| e.tag);
    sub.sort_by_key(|e| e.tag);
    exif.sort_by_key(|e| e.tag);
    gps.sort_by_key(|e| e.tag);
    interop.sort_by_key(|e| e.tag);

    // A directory without entries is not written.
    let table = |ifd: &[Entry]| if ifd.is_empty() { 0 } else { table_size(ifd.len()) };
    let ifd0_off = 8usize;
    let sub_off = ifd0_off + table(&ifd0);
    let exif_off = sub_off + table(&sub);
    let gps_off = exif_off + table(&exif);
    let interop_off = gps_off + table(&gps);
    let mut heap_off = interop_off + table(&interop);
    if heap_off % 2 == 1 {
        heap_off += 1;
    }
    // Heap layout.
    let mut heap_size = 0usize;
    let mut offsets: Vec<Vec<Option<u32>>> = Vec::new();
    for ifd in [&ifd0, &sub, &exif, &gps, &interop] {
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
            34853 => e.payload = (gps_off as u32).to_le_bytes().to_vec(),
            _ => {}
        }
    }
    for (e, off) in exif.iter_mut().zip(&offsets[2]) {
        match (e.tag, off) {
            (40965, _) => e.payload = (interop_off as u32).to_le_bytes().to_vec(),
            (MAKER_NOTE, Some(at)) if !maker.is_empty() => {
                e.payload = directory_at(&maker, *at as usize);
            }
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
    let ifds = [&ifd0, &sub, &exif, &gps, &interop];
    for (ifd, offs) in ifds.into_iter().zip(&offsets) {
        if ifd.is_empty() {
            continue;
        }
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

/// `base` with the source's entries in place of its own of the same tag.
fn with_source(base: Vec<Entry>, source: &[RawEntry]) -> Vec<Entry> {
    let mut out: BTreeMap<u16, Entry> = base.into_iter().map(|e| (e.tag, e)).collect();
    for e in source {
        let mut e = Entry::from(e);
        if matches!(e.tag, 306 | 36867 | 36868) {
            exif_date(&mut e.payload);
        }
        out.insert(e.tag, e);
    }
    out.into_values().collect()
}

/// Phocus writes "2019-05-31T14:59:00" where EXIF has "2019:05:31 14:59:00",
/// the only form most readers take.
fn exif_date(date: &mut [u8]) {
    if date.len() >= 19 && date[4] == b'-' && date[7] == b'-' && matches!(date[10], b'T' | b' ') {
        date[4] = b':';
        date[7] = b':';
        date[10] = b' ';
    }
}

fn common_ifd0(shot: &ShotInfo, thumb: &(Vec<u8>, usize, usize)) -> Vec<Entry> {
    let base = vec![
        e_ascii(11, crate::SOFTWARE), // ProcessingSoftware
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
    ];
    let mut ifd0 = with_source(base, &shot.source.main);
    // The engine that made the file, not the camera's firmware: that is
    // what tells an outdated conversion from a current one.
    ifd0.retain(|e| e.tag != SOFTWARE);
    ifd0.push(e_ascii(SOFTWARE, crate::SOFTWARE));
    ifd0
}

/// The camera's firmware, which cameras write as the source's Software: a
/// bare version like "v1.25.0-42". A program's name there is not one.
fn camera_firmware(source: &SourceTags) -> Option<String> {
    let text = source.main.iter().find(|e| e.tag == SOFTWARE)?.text();
    let version = text.trim_start_matches(['v', 'V']);
    version.starts_with(|c: char| c.is_ascii_digit()).then_some(text)
}

/// The EXIF directory of a `width` × `height` image: the source's own, and
/// from `shot` what it lacks.
fn exif_entries(shot: &ShotInfo, width: usize, height: usize) -> Vec<Entry> {
    let mut exif = Vec::new();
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
    if !shot.lens.is_empty() {
        exif.push(e_ascii(42036, &shot.lens));
    }
    if let Some(firmware) = camera_firmware(&shot.source) {
        exif.push(e_ascii(CAMERA_FIRMWARE, &firmware));
    }
    let mut exif = with_source(exif, &shot.source.exif);
    for e in exif.iter_mut() {
        match e.tag {
            // The size of the image written, not of the source's.
            40962 => *e = e_u32s(40962, &[width as u32]),
            40963 => *e = e_u32s(40963, &[height as u32]),
            _ => {}
        }
    }
    // LensModel came with EXIF 2.3; a later version stays.
    match exif.iter_mut().find(|e| e.tag == 36864) {
        Some(e) if e.payload.as_slice() >= EXIF_VERSION.as_slice() => {}
        Some(e) => *e = e_bytes(36864, T_UNDEFINED, EXIF_VERSION),
        None => exif.push(e_bytes(36864, T_UNDEFINED, EXIF_VERSION)),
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
        exif_entries(shot, w, h),
        &shot.source,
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
        exif_entries(shot, width, height),
        &shot.source,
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
            ..Default::default()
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

    /// A big-endian field: tag, type, count, value bytes.
    type Field = (u16, u16, u32, Vec<u8>);

    /// A big-endian directory for a place `at` bytes into the file, its
    /// longer values behind it.
    fn big_directory(fields: &[Field], at: usize) -> Vec<u8> {
        let mut table = (fields.len() as u16).to_be_bytes().to_vec();
        let mut heap: Vec<u8> = Vec::new();
        for (tag, typ, count, value) in fields {
            table.extend(tag.to_be_bytes());
            table.extend(typ.to_be_bytes());
            table.extend(count.to_be_bytes());
            if value.len() > 4 {
                let to = at + table_size(fields.len()) + heap.len();
                table.extend((to as u32).to_be_bytes());
                heap.extend(value);
            } else {
                let mut four = value.clone();
                four.resize(4, 0);
                table.extend(four);
            }
        }
        table.extend([0; 4]);
        table.extend(heap);
        table
    }

    fn text(tag: u16, s: &str) -> Field {
        let v = [s.as_bytes(), b"\0"].concat();
        (tag, T_ASCII, v.len() as u32, v)
    }

    /// A big-endian source, as Phocus writes FFF files, with every kind of
    /// directory a conversion carries over.
    fn big_endian_source() -> Vec<u8> {
        let longs = |v: &[u32]| -> Vec<u8> { v.iter().flat_map(|x| x.to_be_bytes()).collect() };
        let pointer = |tag, at: usize| (tag, T_LONG, 1, longs(&[at as u32]));
        let (exif_at, gps_at, interop_at, maker_at) = (1000, 2000, 3000, 4000);
        let maker = big_directory(
            &[
                (0x11, T_LONG, 1, longs(&[15])),
                text(0x15, "X1D II 50C"),
                (0x46, T_RATIONAL, 1, longs(&[1000, 1000])),
            ],
            maker_at,
        );
        let ifd0 = [
            text(271, "Hasselblad"),
            text(272, "Hasselblad X1DM2-50c"),
            (273, T_LONG, 1, longs(&[12345])), // layout: not carried over
            text(305, "10.00.07.69"),
            text(315, "A Photographer"),
            (700, T_BYTE, 9, b"<x:xmp/>\n".to_vec()),
            (33723, T_LONG, 2, vec![0x1c, 2, 0, 0, 2, 0, 4, 0]),
            pointer(34665, exif_at),
            pointer(34853, gps_at),
        ];
        let exif = [
            (33434, T_RATIONAL, 1, longs(&[1, 320])),
            (36864, T_UNDEFINED, 4, b"0210".to_vec()),
            text(36867, "2019-05-31T14:59:00"),
            (37500, T_UNDEFINED, maker.len() as u32, vec![0; maker.len()]),
            (40962, T_SHORT, 1, 8272u16.to_be_bytes().to_vec()),
            pointer(40965, interop_at),
            (42034, T_RATIONAL, 4, longs(&[21, 1, 21, 1, 4, 1, 4, 1])),
            text(42036, "XCD 21"),
            text(42037, "LENS-SERIAL"),
        ];
        let gps = [
            text(1, "N"),
            (2, T_RATIONAL, 3, longs(&[57, 1, 42, 1, 0, 1])),
        ];
        let interop = [text(1, "R98")];

        let mut file = b"MM\0*".to_vec();
        file.extend(longs(&[8]));
        let mut place = |at: usize, bytes: &[u8]| {
            assert!(file.len() <= at);
            file.resize(at, 0);
            file.extend(bytes);
        };
        place(8, &big_directory(&ifd0, 8));
        let mut e = big_directory(&exif, exif_at);
        // The maker note's bytes sit apart, as an offset from the file's start.
        e[2 + 12 * 3 + 8..][..4].copy_from_slice(&(maker_at as u32).to_be_bytes());
        place(exif_at, &e);
        place(gps_at, &big_directory(&gps, gps_at));
        place(interop_at, &big_directory(&interop, interop_at));
        place(maker_at, &maker);
        file
    }

    /// Lens, GPS, maker note and the rest of the source's metadata arrive in
    /// the DNG, read back both by our reader and by RAWmakase's.
    #[test]
    fn the_source_metadata_is_carried_over() {
        let source = crate::meta::read(&big_endian_source()).expect("source");
        assert_eq!(source.source.maker.len(), 3);
        let shot = ShotInfo {
            source: source.source,
            ..shot()
        };
        let p = profile::x1d_reference();
        let bytes = write_linear(
            &RgbImage::new(64, 40),
            &shot,
            &EmbeddedProfile {
                profile: &p,
                baseline_offset: 0.0,
            },
            flat_thumb(),
        );

        let info = rawmakase_raw::open(&bytes).expect("open");
        assert_eq!(info.lens, "XCD 21");
        assert_eq!((info.raw_width, info.raw_height), (64, 40));

        let out = crate::meta::read(&bytes).expect("read back");
        assert_eq!(out.lens, "XCD 21");
        assert_eq!(out.model, "Hasselblad X1DM2-50c");
        // The engine signs the file; the firmware moves to its own tag.
        assert_eq!(out.software, crate::SOFTWARE);
        assert!(out.software.contains(env!("CARGO_PKG_VERSION")));
        assert_eq!((out.shutter, out.sensor_code), (1.0 / 320.0, Some(15)));
        assert_eq!(out.total_gain, Some(1.0));

        let get = |entries: &[RawEntry], tag: u16| {
            entries
                .iter()
                .find(|e| e.tag == tag)
                .unwrap_or_else(|| panic!("tag {tag} is missing"))
                .clone()
        };
        let s = &out.source;
        assert_eq!(get(&s.main, 315).text(), "A Photographer");
        assert_eq!(get(&s.main, 700).data, b"<x:xmp/>\n");
        assert_eq!(get(&s.main, 33723).data, [0x1c, 2, 0, 0, 2, 0, 4, 0]);
        assert_eq!(get(&s.exif, 36864).data, EXIF_VERSION);
        assert_eq!(get(&s.exif, 36867).text(), "2019:05:31 14:59:00");
        assert_eq!(get(&s.exif, 40962).int(true), Some(64));
        assert_eq!(get(&s.exif, 42034).reals(true), [21.0, 21.0, 4.0, 4.0]);
        assert_eq!(get(&s.exif, 42037).text(), "LENS-SERIAL");
        assert_eq!(get(&s.exif, CAMERA_FIRMWARE).text(), "10.00.07.69");
        // From the shot, as the source has none.
        assert_eq!(get(&s.exif, 37386).reals(true), [45.0]);
        assert_eq!(get(&s.gps, 2).reals(true), [57.0, 42.0, 0.0]);
        assert_eq!(get(&s.interop, 1).text(), "R98");
        assert_eq!(get(&s.maker, 0x15).text(), "X1D II 50C");
    }

    /// A lens known only from elsewhere in the file is still named.
    #[test]
    fn a_lens_without_its_own_tag_is_written() {
        let shot = ShotInfo {
            lens: "XCD 45".into(),
            ..shot()
        };
        let bytes = write_bayer(
            &[0.5; 48 * 32],
            48,
            32,
            [0, 1, 1, 2],
            &shot,
            &profile::X1D_XYZ_TO_CAM_D65,
            flat_thumb(),
        );
        assert_eq!(rawmakase_raw::open(&bytes).expect("open").lens, "XCD 45");
    }
}
