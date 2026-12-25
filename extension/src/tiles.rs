//! Film tiles: the open photo, with its own edit from the catalog, under
//! each film. Cached per photo and edit under the extension's data folder.
//!
//! Two passes render per edit. The 560 px pass covers every look at once:
//! the app renders the edited photo without film, and each film's cube is
//! applied to that here — the filmstrip, and the stage's instant
//! placeholder. The 2048 px pass is the app's own render (`rawmakase
//! render --catalog`), grain included, on demand — the selected look and
//! the base rendering only — into a `large/` subfolder of the same cache folder, so pruning a
//! photo's folder takes both. Decoding the JPEGs happens on a worker
//! thread here, never on the UI thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
pub enum Tile {
    Pending,
    Ready(PathBuf),
    Failed,
}

/// What tiles show: a photo in one state of its edit.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub photo: PathBuf,
    /// [`crate::appctl::AppState::edit_key`].
    pub edit: String,
}

#[derive(Default)]
pub struct Tiles {
    /// By look name (the preset's and cube's name).
    pub map: HashMap<String, Tile>,
    pub running: bool,
    pub done: usize,
    pub total: usize,
    pub error: Option<String>,
    /// What the current map was rendered for.
    pub source: Option<Source>,
    pub generation: u64,
    /// The sharp pass: only the looks the stage asked for.
    pub large: HashMap<String, Tile>,
    pub large_running: bool,
    pub large_generation: u64,
    /// Large looks rendered again after an unreadable cache file; a second
    /// failure stays failed, and the 560 px tile keeps showing.
    pub large_retried: HashSet<String>,
}

/// A stable key for a cache folder: the photo's path, size and mtime, its
/// edit, and a fingerprint of the baked assets so a rebake invalidates old
/// tiles.
fn cache_key(source: &Source, fingerprint: &str) -> String {
    let photo = &source.photo;
    let meta = std::fs::metadata(photo).ok();
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let id = format!(
        "{}|{len}|{mtime}|{}|{fingerprint}",
        photo.display(),
        source.edit
    );
    hb_film::preset::uuid32(&id)[..16].to_string()
}

/// Everything the renders of one photo need.
#[derive(Clone)]
pub struct Renderer {
    pub app_bin: PathBuf,
    pub data_dir: PathBuf,
    /// The baked assets: `presets/` and `looks/<group>/`.
    pub assets: PathBuf,
    pub group: String,
    /// The identity look: the photo's edit without film.
    pub base_look: String,
    /// The catalog holding the photo's edit.
    pub catalog: PathBuf,
    /// A fingerprint of the baked assets.
    pub fingerprint: String,
}

impl Renderer {
    fn cache_dir(&self, source: &Source) -> PathBuf {
        self.data_dir
            .join("extension-data/dev.tamiola.hasselblad-engine/film-tiles")
            .join(cache_key(source, &self.fingerprint))
    }

    /// The shipped preset of `look`, the one its 100%-and-6x6 renders use.
    fn shipped_xmp(&self, look: &str) -> PathBuf {
        self.assets.join("presets").join(format!("{look}.xmp"))
    }

    /// One render by the app: the photo with its own edit from the
    /// catalog, the preset at `xmp` on top. Written beside `out` and
    /// moved into place, so a file that exists is complete.
    fn render(&self, photo: &Path, xmp: &Path, edge: u32, out: &Path) -> Result<(), String> {
        let part = out.with_extension("part.jpg");
        let output = std::process::Command::new(&self.app_bin)
            .arg("render")
            .arg(photo)
            .arg(&part)
            .arg("--catalog")
            .arg(&self.catalog)
            .arg("--xmp")
            .arg(xmp)
            .arg("--max-edge")
            .arg(edge.to_string())
            .args(["--gpu", "--overwrite"])
            .output()
            .map_err(|e| format!("the app's renderer did not start: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let why = stderr.lines().rev().find(|l| !l.trim().is_empty());
            return Err(format!(
                "could not render the photo: {}",
                why.unwrap_or("no reason given")
            ));
        }
        std::fs::rename(&part, out).map_err(|e| e.to_string())
    }

    /// `look`'s cube on the already rendered `base`. A look is the last
    /// color step the app applies, so this matches its own render (to
    /// 0.5 of 255 on average) without developing the photo again.
    fn apply_cube(&self, base: &image::RgbImage, look: &str, out: &Path) -> Result<(), String> {
        let path = self
            .assets
            .join("looks")
            .join(&self.group)
            .join(format!("{look}.cube"));
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let cube = hb_film::cube::Cube::read(&text).map_err(|e| format!("{e:#}"))?;
        let mut img = base.clone();
        for px in img.pixels_mut() {
            px.0 = cube
                .sample(px.0.map(|v| v as f64 / 255.0))
                .map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8);
        }
        let part = out.with_extension("part.jpg");
        let file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        image::codecs::jpeg::JpegEncoder::new_with_quality(std::io::BufWriter::new(file), 90)
            .encode_image(&img)
            .map_err(|e| e.to_string())?;
        std::fs::rename(&part, out).map_err(|e| e.to_string())
    }
}

/// Starts every look's 560 px tile for `source`: one render of the edited
/// photo by the app, then each film's cube on it. Progress lands in
/// `shared` and repaints `ctx`; cached tiles are ready at once.
pub fn spawn(
    shared: Arc<Mutex<Tiles>>,
    ctx: eframe::egui::Context,
    renderer: Renderer,
    looks: Vec<String>,
    source: Source,
    edge: u32,
) {
    let generation = {
        let mut t = shared.lock().unwrap();
        t.generation += 1;
        t.source = Some(source.clone());
        t.running = true;
        t.error = None;
        t.total = looks.len();
        t.done = 0;
        t.map = looks.iter().map(|l| (l.clone(), Tile::Pending)).collect();
        // A new photo or edit starts the sharp pass over too.
        t.large.clear();
        t.large_retried.clear();
        t.large_running = false;
        t.large_generation += 1;
        t.generation
    };
    std::thread::spawn(move || {
        // Files one look's outcome; false once a newer pass took over.
        let file = |look: &str, result: Result<PathBuf, String>| -> bool {
            let mut t = shared.lock().unwrap();
            if t.generation != generation {
                return false;
            }
            t.done += 1;
            match result {
                Ok(path) => {
                    t.map.insert(look.to_string(), Tile::Ready(path));
                }
                Err(e) => {
                    t.map.insert(look.to_string(), Tile::Failed);
                    t.error = Some(e);
                }
            }
            drop(t);
            ctx.request_repaint();
            true
        };
        let cache = renderer.cache_dir(&source);
        let _ = std::fs::create_dir_all(&cache);
        prune_siblings(&cache);
        let tile = |look: &str| cache.join(format!("{look}.jpg"));

        let base_path = tile(&renderer.base_look);
        let base = if base_path.exists() {
            Ok(())
        } else {
            renderer.render(
                &source.photo,
                &renderer.shipped_xmp(&renderer.base_look),
                edge,
                &base_path,
            )
        }
        .and_then(|()| {
            image::open(&base_path)
                .map(|i| i.to_rgb8())
                .map_err(|e| e.to_string())
        });
        if !file(
            &renderer.base_look,
            base.as_ref()
                .map(|_| base_path.clone())
                .map_err(Clone::clone),
        ) {
            return;
        }
        for look in looks.iter().filter(|l| **l != renderer.base_look) {
            let out = tile(look);
            let result = match &base {
                _ if out.exists() => Ok(out),
                Ok(img) => renderer.apply_cube(img, look, &out).map(|()| out),
                Err(e) => Err(e.clone()),
            };
            if !file(look, result) {
                return;
            }
        }
        let mut t = shared.lock().unwrap();
        if t.generation == generation {
            t.running = false;
        }
        drop(t);
        ctx.request_repaint();
    });
}

/// One sharp render: a look at a strength with a grain choice. The
/// `key` names the cache file and the texture (`large/{key}`); a key
/// equal to the look means the shipped preset (100%, the film's 6x6
/// grain) and renders through it, any other combination renders through
/// a preset written beside the cache.
#[derive(Clone, Debug, PartialEq)]
pub struct LargeSpec {
    pub key: String,
    pub look: String,
    /// 1 is 100%.
    pub amount: f64,
    pub grain: hb_film::grain::GrainSettings,
}

impl LargeSpec {
    fn shipped(&self) -> bool {
        self.key == self.look
    }
}

/// Starts the sharp pass: `specs` (the selected film as set up, the
/// compare side, and the base) at `edge` pixels, each a full render by
/// the app, into the photo's `large/` cache folder. Cached files are
/// ready at once; a newer call or a new photo orphans this one. A spec
/// that fails stays [`Tile::Failed`], and the window keeps its 560 px
/// tile — sharpness is an upgrade, never a condition.
pub fn spawn_large(
    shared: Arc<Mutex<Tiles>>,
    ctx: eframe::egui::Context,
    renderer: Renderer,
    specs: Vec<LargeSpec>,
    source: Source,
    edge: u32,
) {
    let generation = {
        let mut t = shared.lock().unwrap();
        // The small pass owns `source`; a mismatch means the window is
        // about to re-sync, and this call is already stale.
        if t.source.as_ref() != Some(&source) {
            return;
        }
        t.large_generation += 1;
        t.large_running = true;
        for spec in &specs {
            if !matches!(t.large.get(&spec.key), Some(Tile::Ready(_))) {
                t.large.insert(spec.key.clone(), Tile::Pending);
            }
        }
        t.large_generation
    };
    std::thread::spawn(move || {
        let cache = renderer.cache_dir(&source).join("large");
        let _ = std::fs::create_dir_all(&cache);
        for spec in &specs {
            let out = cache.join(format!("{}.jpg", spec.key));
            let result = if out.exists() {
                Ok(())
            } else {
                spec_xmp(&renderer, &cache, spec)
                    .and_then(|xmp| renderer.render(&source.photo, &xmp, edge, &out))
            };
            let mut t = shared.lock().unwrap();
            if t.large_generation != generation {
                return;
            }
            let tile = match result {
                Ok(()) => Tile::Ready(out),
                Err(_) => Tile::Failed,
            };
            t.large.insert(spec.key.clone(), tile);
            drop(t);
            ctx.request_repaint();
        }
        let mut t = shared.lock().unwrap();
        if t.large_generation == generation {
            t.large_running = false;
        }
        drop(t);
        ctx.request_repaint();
    });
}

/// The preset a spec renders through: the shipped one, or one written
/// beside the cache carrying the look at its amount plus the grain.
fn spec_xmp(renderer: &Renderer, cache: &Path, spec: &LargeSpec) -> Result<PathBuf, String> {
    if spec.shipped() {
        return Ok(renderer.shipped_xmp(&spec.look));
    }
    let path = cache.join(format!("{}.xmp", spec.key));
    let xmp = hb_film::preset::preset_with(
        &spec.key,
        &renderer.group,
        Some((&spec.look, spec.amount)),
        Some(&spec.grain),
    );
    std::fs::write(&path, xmp).map_err(|e| e.to_string())?;
    Ok(path)
}

/// The long edge of the strip-sized copy each 560 px tile decodes to.
/// The GPU has no mipmaps here, so minifying the full tile far below
/// half size would shimmer; small frames draw this copy instead.
pub const THUMB_EDGE: u32 = 272;

/// A tile file for the worker to open off the UI thread.
pub struct DecodeJob {
    /// The texture key the window files the image under: the look's name,
    /// or `large/{key}` for the sharp pass.
    pub key: String,
    pub path: PathBuf,
    /// Also reduce the tile to a print-value grid — the base tile wants
    /// one, so the stage's hover can read scene stops under the pointer.
    pub luma: bool,
    /// Also decode a [`THUMB_EDGE`] copy for the strip's frames.
    pub thumb: bool,
}

/// What the decode worker sends back.
pub enum DecodeOut {
    Image {
        key: String,
        path: PathBuf,
        image: eframe::egui::ColorImage,
        luma: Option<LumaMap>,
        /// The strip-sized copy, when the job asked for one.
        thumb: Option<eframe::egui::ColorImage>,
    },
    /// The file would not decode; the window deletes it and decides
    /// whether to render it again.
    Failed { key: String, path: PathBuf },
}

/// The base tile reduced to encoded luminance (the tone curves' y axis)
/// on a coarse grid: what the stage's hover samples.
pub struct LumaMap {
    w: usize,
    h: usize,
    v: Vec<f32>,
}

impl LumaMap {
    /// At most `EDGE` cells on the long side: plenty for "roughly where
    /// this tone sits", and cheap to keep.
    const EDGE: u32 = 160;

    fn from_rgba(rgba: &image::RgbaImage) -> Self {
        let step = (rgba.width().max(rgba.height()))
            .div_ceil(Self::EDGE)
            .max(1);
        let w = rgba.width().div_ceil(step) as usize;
        let h = rgba.height().div_ceil(step) as usize;
        let mut v = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let px = rgba.get_pixel(
                    (x as u32 * step).min(rgba.width() - 1),
                    (y as u32 * step).min(rgba.height() - 1),
                );
                let lum = 0.2126 * srgb_decode(px[0] as f32 / 255.0)
                    + 0.7152 * srgb_decode(px[1] as f32 / 255.0)
                    + 0.0722 * srgb_decode(px[2] as f32 / 255.0);
                v.push(srgb_encode(lum));
            }
        }
        Self { w, h, v }
    }

    /// The print value at `(u, v)` in 0..=1 across the photo.
    pub fn sample(&self, u: f32, v: f32) -> f32 {
        let x = ((u * self.w as f32) as usize).min(self.w.saturating_sub(1));
        let y = ((v * self.h as f32) as usize).min(self.h.saturating_sub(1));
        self.v[y * self.w + x]
    }
}

fn srgb_decode(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb_encode(y: f32) -> f32 {
    if y <= 0.0031308 {
        12.92 * y
    } else {
        1.055 * y.powf(1.0 / 2.4) - 0.055
    }
}

/// Starts the decode worker: tile files in, [`DecodeOut`]s out, one
/// repaint per result. The worker ends with the window, when its sender
/// drops.
pub fn spawn_decoder(
    ctx: eframe::egui::Context,
) -> (mpsc::Sender<DecodeJob>, Arc<Mutex<Vec<DecodeOut>>>) {
    let (tx, rx) = mpsc::channel::<DecodeJob>();
    let out: Arc<Mutex<Vec<DecodeOut>>> = Arc::new(Mutex::new(Vec::new()));
    let shared = out.clone();
    std::thread::spawn(move || {
        while let Ok(job) = rx.recv() {
            let decoded = image::open(&job.path).ok().map(|img| {
                let rgba = img.to_rgba8();
                let luma = job.luma.then(|| LumaMap::from_rgba(&rgba));
                let thumb = (job.thumb
                    && rgba.width().max(rgba.height()) > THUMB_EDGE * 3 / 2)
                    .then(|| {
                        let (w, h) = (rgba.width().max(1), rgba.height().max(1));
                        let scale = THUMB_EDGE as f32 / w.max(h) as f32;
                        let tw = ((w as f32 * scale).round() as u32).max(1);
                        let th = ((h as f32 * scale).round() as u32).max(1);
                        let small = image::imageops::resize(
                            &rgba,
                            tw,
                            th,
                            image::imageops::FilterType::CatmullRom,
                        );
                        eframe::egui::ColorImage::from_rgba_unmultiplied(
                            [tw as usize, th as usize],
                            small.as_raw(),
                        )
                    });
                let size = [rgba.width() as usize, rgba.height() as usize];
                (
                    eframe::egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
                    luma,
                    thumb,
                )
            });
            let result = match decoded {
                Some((image, luma, thumb)) => DecodeOut::Image {
                    key: job.key,
                    path: job.path,
                    image,
                    luma,
                    thumb,
                },
                None => DecodeOut::Failed {
                    key: job.key,
                    path: job.path,
                },
            };
            shared.lock().unwrap().push(result);
            ctx.request_repaint();
        }
    });
    (tx, out)
}

/// Keeps the last few photos' tile folders.
fn prune_siblings(current: &Path) {
    let Some(parent) = current.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let mut dirs: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.path().is_dir() && e.path() != current)
        .filter_map(|e| {
            let t = e.metadata().ok()?.modified().ok()?;
            Some((t, e.path()))
        })
        .collect();
    dirs.sort_by_key(|(t, _)| *t);
    while dirs.len() > 5 {
        let (_, dir) = dirs.remove(0);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The luma grid reads the same encoded luminance the tone curves
    /// plot: a flat grey tile samples to its own value everywhere.
    #[test]
    fn luma_map_reads_encoded_luminance() {
        let grey = image::RgbaImage::from_pixel(320, 240, image::Rgba([128, 128, 128, 255]));
        let map = LumaMap::from_rgba(&grey);
        // Encoded luminance of flat grey is that grey itself.
        for (u, v) in [(0.0, 0.0), (0.5, 0.5), (1.0, 1.0)] {
            let got = map.sample(u, v);
            assert!((got - 128.0 / 255.0).abs() < 0.004, "{got}");
        }
        // Encode and decode agree around the curve's working range.
        for y in [0.0f32, 0.002, 0.18, 0.5, 1.0] {
            assert!((srgb_decode(srgb_encode(y)) - y).abs() < 1e-5);
        }
    }
}
