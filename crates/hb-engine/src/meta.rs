//! A small TIFF/IFD walker for the Hasselblad metadata the engine needs
//! beyond what `rawmakase-raw` reports: the maker note's calibration
//! tables, gain tags and embedded matrices. 3FR and FFF are plain TIFFs,
//! offsets from the file start; the maker note is itself an IFD whose
//! offsets are also from the file start.

use anyhow::{Result, bail};

/// One parsed IFD entry.
#[derive(Clone, Debug)]
pub struct RawEntry {
    pub tag: u16,
    pub typ: u16,
    pub count: u32,
    /// The payload bytes (out-of-line data resolved).
    pub data: Vec<u8>,
}

/// What the engine reads from the file's own metadata.
#[derive(Clone, Debug, Default)]
pub struct Meta {
    pub make: String,
    pub model: String,
    pub software: String,
    pub iso: f64,
    pub shutter: f64,
    pub aperture: f64,
    pub focal: f64,
    pub lens: String,
    pub date_time: String,
    pub orientation: u16,
    /// AsShotNeutral (0xc628), green-normalized camera response to the
    /// shot's illuminant.
    pub as_shot_neutral: Option<[f64; 3]>,
    /// The file's own 3×3 matrix (0xc621 in 3FR, 0xc622 in FFF; row-major).
    pub file_matrix: Option<[[f64; 3]; 3]>,
    /// FFF tag 0x2a carries three leading values before the same matrix.
    pub analog_balance: Option<[f64; 3]>,
    /// The raw IFD's BlackLevel and WhiteLevel tags.
    pub black_level: Option<f64>,
    pub white_level: Option<u32>,
    /// DefaultCropOrigin / DefaultCropSize of the raw IFD.
    pub crop_origin: Option<[u32; 2]>,
    pub crop_size: Option<[u32; 2]>,
    /// Maker note sensor code (0x11) and coating (0x16): the sensor
    /// generation, which keys per-sensor calibration.
    pub sensor_code: Option<u32>,
    pub coating_code: Option<u32>,
    /// Maker note 0x45: the sensor's base ISO.
    pub base_iso: Option<f64>,
    /// Maker note 0x46: the total gain over base (16.0 at ISO 1600 on a
    /// base-100 X1D; includes the digital part above the top analog gain).
    pub total_gain: Option<f64>,
    /// Maker note 0x36: twelve rationals, three per channel (R, G, G2, B);
    /// shape matches a per-channel noise description (studied in
    /// `hb-cli inspect`).
    pub tag_36: Vec<f64>,
    /// Maker note 0x42: a per-file table (2048 u16 in 3FR; studied in
    /// `hb-cli inspect`).
    pub tag_42: Option<RawEntry>,
    /// Maker note 0x19: a blob starting "GAIN".
    pub tag_19: Option<RawEntry>,
    /// Every maker-note entry, for `inspect`.
    pub maker_entries: Vec<RawEntry>,
    /// The descriptive metadata a conversion carries over unchanged.
    pub source: SourceTags,
}

/// The source file's own metadata directories, for the DNG writer to carry
/// over. Values are little-endian whatever the source's byte order, and
/// pointers between directories are left out: the writer makes its own.
#[derive(Clone, Debug, Default)]
pub struct SourceTags {
    /// The descriptive tags of IFD0 ([`MAIN_TAGS`]).
    pub main: Vec<RawEntry>,
    /// The whole EXIF directory. A maker note is here only when it is not
    /// Hasselblad's, as the bytes the file holds.
    pub exif: Vec<RawEntry>,
    pub gps: Vec<RawEntry>,
    pub interop: Vec<RawEntry>,
    /// The entries of Hasselblad's maker note. Its offsets count from the
    /// file's start, so it is written anew rather than copied as bytes.
    pub maker: Vec<RawEntry>,
}

/// The IFD0 tags that describe the photo rather than the file's layout or
/// its color, which the writer decides for itself.
const MAIN_TAGS: &[u16] = &[
    269,   // DocumentName
    270,   // ImageDescription
    271,   // Make
    272,   // Model
    282,   // XResolution
    283,   // YResolution
    296,   // ResolutionUnit
    SOFTWARE, // the camera's firmware
    306,   // DateTime
    315,   // Artist
    316,   // HostComputer
    700,   // XMP
    18246, // Rating
    18249, // RatingPercent
    33432, // Copyright
    IPTC,
    34377, // Photoshop image resources
    40091, // XPTitle
    40092, // XPComment
    40093, // XPAuthor
    40094, // XPKeywords
    40095, // XPSubject
    50735, // CameraSerialNumber
    50736, // LensInfo
    50740, // DNGPrivateData
    50827, // OriginalRawFileName
];

/// Software. The writer names itself here and moves what the source had.
pub const SOFTWARE: u16 = 305;
const IPTC: u16 = 33723;
const EXIF_IFD: u16 = 34665;
const GPS_IFD: u16 = 34853;
const INTEROP_IFD: u16 = 40965;
const MAKER_NOTE: u16 = 37500;
const T_UNDEFINED: u16 = 7;
const T_IFD: u16 = 13;

const TYPE_SIZE: [usize; 14] = [0, 1, 1, 2, 4, 8, 1, 1, 2, 4, 8, 4, 8, 4];

fn type_size(t: u16) -> usize {
    TYPE_SIZE.get(t as usize).copied().unwrap_or(1)
}

struct Reader<'a> {
    bytes: &'a [u8],
    little: bool,
}

impl<'a> Reader<'a> {
    fn u16(&self, at: usize) -> Option<u16> {
        let b = self.bytes.get(at..at + 2)?;
        Some(if self.little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    }
    fn u32(&self, at: usize) -> Option<u32> {
        let b = self.bytes.get(at..at + 4)?;
        let a: [u8; 4] = b.try_into().ok()?;
        Some(if self.little {
            u32::from_le_bytes(a)
        } else {
            u32::from_be_bytes(a)
        })
    }

    /// The entries of the IFD at `at`, out-of-line payloads resolved.
    fn ifd(&self, at: usize) -> Option<(Vec<RawEntry>, usize)> {
        let n = self.u16(at)? as usize;
        if n > 512 {
            return None;
        }
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            let e = at + 2 + 12 * i;
            let tag = self.u16(e)?;
            let typ = self.u16(e + 2)?;
            let count = self.u32(e + 4)?;
            let size = type_size(typ).checked_mul(count as usize)?;
            if size > 64 << 20 {
                continue;
            }
            let src = if size <= 4 {
                e + 8
            } else {
                self.u32(e + 8)? as usize
            };
            // One entry pointing past the file doesn't cost the others.
            let Some(data) = self.bytes.get(src..src + size) else {
                continue;
            };
            let data = data.to_vec();
            entries.push(RawEntry {
                tag,
                typ,
                count,
                data,
            });
        }
        let next = self.u32(at + 2 + 12 * n)? as usize;
        Some((entries, next))
    }

    /// Where the value of the entry `tag` of the IFD at `at` is.
    fn value_offset(&self, at: usize, tag: u16) -> Option<usize> {
        let n = self.u16(at)? as usize;
        let e = (0..n)
            .map(|i| at + 2 + 12 * i)
            .find(|e| self.u16(*e) == Some(tag))?;
        let size = type_size(self.u16(e + 2)?).checked_mul(self.u32(e + 4)? as usize)?;
        if size <= 4 {
            Some(e + 8)
        } else {
            Some(self.u32(e + 8)? as usize)
        }
    }

    /// Where the maker note of the EXIF directory starts.
    fn maker_note_offset(&self) -> Option<usize> {
        let ifd0 = self.u32(4)? as usize;
        let exif = self.u32(self.value_offset(ifd0, EXIF_IFD)?)? as usize;
        self.value_offset(exif, MAKER_NOTE)
    }
}

impl RawEntry {
    /// The entry with its values in little-endian order.
    fn into_little(mut self, little: bool) -> Self {
        let width = match self.typ {
            3 | 8 => 2,
            4 | 5 | 9 | 10 | 11 | 13 => 4,
            12 => 8,
            _ => 1,
        };
        if !little && width > 1 {
            self.data.chunks_exact_mut(width).for_each(<[u8]>::reverse);
        }
        self
    }
    /// The first value as an integer, following the entry's type.
    pub fn int(&self, little: bool) -> Option<i64> {
        self.ints(little).into_iter().next()
    }
    pub fn ints(&self, little: bool) -> Vec<i64> {
        let s = type_size(self.typ);
        let take = |b: &[u8]| -> i64 {
            let mut v: u64 = 0;
            for (i, byte) in b.iter().enumerate() {
                let shift = if little { 8 * i } else { 8 * (b.len() - 1 - i) };
                v |= (*byte as u64) << shift;
            }
            match self.typ {
                6 => v as u8 as i8 as i64,
                8 => v as u16 as i16 as i64,
                9 => v as u32 as i32 as i64,
                _ => v as i64,
            }
        };
        self.data.chunks_exact(s).map(take).collect()
    }
    /// Every value as a real (rationals divided out).
    pub fn reals(&self, little: bool) -> Vec<f64> {
        match self.typ {
            5 | 10 => {
                let signed = self.typ == 10;
                self.data
                    .chunks_exact(8)
                    .map(|c| {
                        let p = |b: &[u8]| -> i64 {
                            let a: [u8; 4] = b.try_into().unwrap();
                            let v = if little {
                                u32::from_le_bytes(a)
                            } else {
                                u32::from_be_bytes(a)
                            };
                            if signed { v as i32 as i64 } else { v as i64 }
                        };
                        let (n, d) = (p(&c[..4]), p(&c[4..]));
                        if d == 0 { 0.0 } else { n as f64 / d as f64 }
                    })
                    .collect()
            }
            11 => self
                .data
                .chunks_exact(4)
                .map(|c| {
                    let a: [u8; 4] = c.try_into().unwrap();
                    f32::from_bits(if little {
                        u32::from_le_bytes(a)
                    } else {
                        u32::from_be_bytes(a)
                    }) as f64
                })
                .collect(),
            12 => self
                .data
                .chunks_exact(8)
                .map(|c| {
                    let a: [u8; 8] = c.try_into().unwrap();
                    f64::from_bits(if little {
                        u64::from_le_bytes(a)
                    } else {
                        u64::from_be_bytes(a)
                    })
                })
                .collect(),
            _ => self.ints(little).into_iter().map(|v| v as f64).collect(),
        }
    }
    pub fn text(&self) -> String {
        let end = self.data.iter().position(|&b| b == 0).unwrap_or(self.data.len());
        String::from_utf8_lossy(&self.data[..end]).trim().to_string()
    }
}

/// Reads the engine's metadata from a 3FR or FFF in memory.
pub fn read(bytes: &[u8]) -> Result<Meta> {
    let little = match bytes.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") => false,
        _ => bail!("not a TIFF"),
    };
    let r = Reader { bytes, little };
    let mut meta = Meta::default();
    let mut queue: Vec<(usize, bool)> = Vec::new(); // (offset, is_maker_note)
    let mut seen = std::collections::HashSet::new();
    if let Some(first) = r.u32(4) {
        queue.push((first as usize, false));
    }
    while let Some((at, maker)) = queue.pop() {
        if !seen.insert(at) || at == 0 {
            continue;
        }
        let Some((entries, next)) = r.ifd(at) else {
            continue;
        };
        if next != 0 && !maker {
            queue.push((next, false));
        }
        for e in &entries {
            if maker {
                collect_maker(&mut meta, e, little);
                continue;
            }
            match e.tag {
                271 => meta.make = e.text(),
                272 => meta.model = e.text(),
                274 => meta.orientation = e.int(little).unwrap_or(1) as u16,
                SOFTWARE => meta.software = e.text(),
                306 => meta.date_time = e.text(),
                330 => {
                    for v in e.ints(little) {
                        queue.push((v as usize, false));
                    }
                }
                33434 => meta.shutter = e.reals(little).first().copied().unwrap_or(0.0),
                33437 => meta.aperture = e.reals(little).first().copied().unwrap_or(0.0),
                34855 => meta.iso = e.int(little).unwrap_or(0) as f64,
                37386 => meta.focal = e.reals(little).first().copied().unwrap_or(0.0),
                42036 => meta.lens = e.text(),
                34665 => {
                    if let Some(v) = e.int(little) {
                        queue.push((v as usize, false));
                    }
                }
                0x927c => {
                    // The maker note is an IFD at the payload's own file
                    // offset; recover it from the data we copied by
                    // scanning for it in the file (entry data offset lost),
                    // so parse it in place via the raw entry source below.
                }
                0xc628 => {
                    let v = e.reals(little);
                    if v.len() == 3 && v.iter().all(|x| x.is_finite() && *x > 0.0) {
                        meta.as_shot_neutral = Some([v[0], v[1], v[2]]);
                    }
                }
                0xc61a => meta.black_level = e.reals(little).first().copied(),
                0xc61d => meta.white_level = e.int(little).map(|v| v as u32),
                0xc61f => {
                    let v = e.ints(little);
                    if v.len() == 2 {
                        meta.crop_origin = Some([v[0] as u32, v[1] as u32]);
                    }
                }
                0xc620 => {
                    let v = e.ints(little);
                    if v.len() == 2 {
                        meta.crop_size = Some([v[0] as u32, v[1] as u32]);
                    }
                }
                _ => collect_maker_shared(&mut meta, e, little),
            }
        }
        // The maker note needs its file offset, which `ifd` resolved into
        // `data` already for small entries; find it from the table itself.
        if !maker {
            let n = r.u16(at).unwrap_or(0) as usize;
            for i in 0..n {
                let e = at + 2 + 12 * i;
                if r.u16(e) == Some(0x927c) {
                    let count = r.u32(e + 4).unwrap_or(0) as usize;
                    let off = if count <= 4 { e + 8 } else { r.u32(e + 8).unwrap_or(0) as usize };
                    queue.push((off, true));
                }
            }
        }
    }
    meta.source = source_tags(&r);
    Ok(meta)
}

/// Collects what [`SourceTags`] carries over.
fn source_tags(r: &Reader) -> SourceTags {
    let mut out = SourceTags::default();
    let Some((ifd0, _)) = r.u32(4).and_then(|at| r.ifd(at as usize)) else {
        return out;
    };
    // The directory an entry of `from` points to.
    let directory = |from: &[RawEntry], tag: u16| -> Vec<RawEntry> {
        from.iter()
            .find(|e| e.tag == tag)
            .and_then(|e| e.int(r.little))
            .and_then(|at| r.ifd(at as usize))
            .map(|(entries, _)| entries)
            .unwrap_or_default()
    };
    let carried = |entries: Vec<RawEntry>| -> Vec<RawEntry> {
        entries
            .into_iter()
            .filter(|e| e.count > 0 && e.typ != T_IFD && e.tag != INTEROP_IFD)
            .map(|e| e.into_little(r.little))
            .collect()
    };
    let exif = directory(&ifd0, EXIF_IFD);
    out.gps = carried(directory(&ifd0, GPS_IFD));
    out.interop = carried(directory(&exif, INTEROP_IFD));
    out.exif = carried(exif);

    let hasselblad = ifd0
        .iter()
        .any(|e| e.tag == 271 && e.text().to_ascii_uppercase().starts_with("HASSELBLAD"));
    if hasselblad {
        out.maker = r
            .maker_note_offset()
            .and_then(|at| r.ifd(at))
            .map(|(entries, _)| carried(entries))
            .unwrap_or_default();
        if !out.maker.is_empty() {
            out.exif.retain(|e| e.tag != MAKER_NOTE);
        }
    }

    let main = ifd0.into_iter().filter(|e| MAIN_TAGS.contains(&e.tag));
    out.main = main
        .map(|mut e| {
            if e.tag == IPTC {
                // A byte stream that files often label LONG: its bytes are
                // never swapped.
                e.typ = T_UNDEFINED;
                e.count = e.data.len() as u32;
            }
            e
        })
        .collect();
    out.main = carried(out.main);
    out
}

/// Tags that appear both in IFDs and the maker note (FFF files put the
/// camera matrix and neutral in the maker note).
fn collect_maker_shared(meta: &mut Meta, e: &RawEntry, little: bool) {
    match e.tag {
        0xc621 | 0xc622 => {
            let v = e.reals(little);
            if v.len() == 9 && meta.file_matrix.is_none() {
                meta.file_matrix = Some([
                    [v[0], v[1], v[2]],
                    [v[3], v[4], v[5]],
                    [v[6], v[7], v[8]],
                ]);
            }
        }
        0xc627 => {
            let v = e.reals(little);
            if v.len() == 3 {
                meta.analog_balance = Some([v[0], v[1], v[2]]);
            }
        }
        _ => {}
    }
}

fn collect_maker(meta: &mut Meta, e: &RawEntry, little: bool) {
    meta.maker_entries.push(e.clone());
    match e.tag {
        0x0011 => meta.sensor_code = e.int(little).map(|v| v as u32),
        0x0016 => meta.coating_code = e.int(little).map(|v| v as u32),
        0x0015 if meta.model.is_empty() => meta.model = e.text(),
        0x0019 => meta.tag_19 = Some(e.clone()),
        0x002a => {
            let v = e.reals(little);
            if v.len() == 12 {
                meta.analog_balance.get_or_insert([v[0], v[1], v[2]]);
                meta.file_matrix.get_or_insert([
                    [v[3], v[4], v[5]],
                    [v[6], v[7], v[8]],
                    [v[9], v[10], v[11]],
                ]);
            }
        }
        0x0036 => meta.tag_36 = e.reals(little),
        0x0042 => meta.tag_42 = Some(e.clone()),
        0x0045 => meta.base_iso = e.reals(little).first().copied(),
        0x0046 => meta.total_gain = e.reals(little).first().copied(),
        0xc628 => {
            let v = e.reals(little);
            if v.len() == 3 && meta.as_shot_neutral.is_none() {
                meta.as_shot_neutral = Some([v[0], v[1], v[2]]);
            }
        }
        _ => collect_maker_shared(meta, e, little),
    }
}
