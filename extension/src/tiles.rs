//! Film tiles: the open photo rendered once per look through the app's own
//! headless renderer (`rawmakase render-batch`, which decodes once and
//! renders every job from that), cached per photo under the extension's
//! data folder. Tiles show the photo at default development plus the film
//! preset — the window says so.
//!
//! Two passes render per photo. The 560 px pass covers every look at once:
//! the filmstrip, and the stage's instant placeholder. The 2048 px pass
//! renders on demand — the selected look and the base rendering only —
//! into a `large/` subfolder of the same cache folder, so pruning a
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

#[derive(Default)]
pub struct Tiles {
    /// By look name (the preset's and cube's name).
    pub map: HashMap<String, Tile>,
    pub running: bool,
    pub done: usize,
    pub total: usize,
    pub error: Option<String>,
    /// What the current map was rendered for.
    pub photo: Option<PathBuf>,
    pub generation: u64,
    /// The sharp pass: only the looks the stage asked for.
    pub large: HashMap<String, Tile>,
    pub large_running: bool,
    pub large_generation: u64,
    /// Large looks rendered again after an unreadable cache file; a second
    /// failure stays failed, and the 560 px tile keeps showing.
    pub large_retried: HashSet<String>,
}

/// A stable key for a photo's cache folder: path, size and mtime, plus a
/// fingerprint of the baked assets so a rebake invalidates old tiles.
fn cache_key(photo: &Path, fingerprint: &str) -> String {
    let meta = std::fs::metadata(photo).ok();
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    hb_film::preset::uuid32(&format!("{}|{len}|{mtime}|{fingerprint}", photo.display()))[..16]
        .to_string()
}

/// The photo's tile folder under the extension's data.
fn cache_dir(data_dir: &Path, photo: &Path, fingerprint: &str) -> PathBuf {
    data_dir
        .join("extension-data/dev.tamiola.hasselblad-engine/film-tiles")
        .join(cache_key(photo, fingerprint))
}

/// Starts rendering every look's tile for `photo`; progress lands in
/// `shared` and repaints `ctx`. Already-cached tiles are ready at once.
#[allow(clippy::too_many_arguments)]
pub fn spawn(
    shared: Arc<Mutex<Tiles>>,
    ctx: eframe::egui::Context,
    app_bin: PathBuf,
    data_dir: PathBuf,
    presets_dir: PathBuf,
    looks: Vec<String>,
    photo: PathBuf,
    edge: u32,
    fingerprint: String,
) {
    let generation = {
        let mut t = shared.lock().unwrap();
        t.generation += 1;
        t.photo = Some(photo.clone());
        t.running = true;
        t.error = None;
        t.total = looks.len();
        t.done = 0;
        t.map = looks.iter().map(|l| (l.clone(), Tile::Pending)).collect();
        // A new photo starts the sharp pass over too.
        t.large.clear();
        t.large_retried.clear();
        t.large_running = false;
        t.large_generation += 1;
        t.generation
    };
    std::thread::spawn(move || {
        let cache = cache_dir(&data_dir, &photo, &fingerprint);
        let _ = std::fs::create_dir_all(&cache);
        prune_siblings(&cache);

        // What is already there; what still needs rendering.
        let mut jobs = Vec::new();
        {
            let mut t = shared.lock().unwrap();
            if t.generation != generation {
                return;
            }
            for look in &looks {
                let out = cache.join(format!("{look}.jpg"));
                if out.exists() {
                    t.map.insert(look.clone(), Tile::Ready(out));
                    t.done += 1;
                } else {
                    jobs.push(serde_json::json!({
                        "xmp": presets_dir.join(format!("{look}.xmp")),
                        "output": out,
                    }));
                }
            }
        }
        ctx.request_repaint();
        if jobs.is_empty() {
            let mut t = shared.lock().unwrap();
            if t.generation == generation {
                t.running = false;
            }
            return;
        }
        let jobs_path = cache.join("jobs.json");
        if std::fs::write(&jobs_path, serde_json::to_vec(&jobs).unwrap_or_default()).is_err() {
            let mut t = shared.lock().unwrap();
            t.running = false;
            t.error = Some("could not write the tile job list".into());
            return;
        }
        let mut child = match std::process::Command::new(&app_bin)
            .arg("render-batch")
            .arg(&photo)
            .arg(&jobs_path)
            .arg("--preview-edge")
            .arg(edge.to_string())
            .arg("--quality")
            .arg("88")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let mut t = shared.lock().unwrap();
                t.running = false;
                t.error = Some(format!("render-batch did not start: {e}"));
                return;
            }
        };
        // The outputs appear one by one; pick them up as they land.
        loop {
            let finished = matches!(child.try_wait(), Ok(Some(_)));
            let mut progressed = false;
            {
                let mut t = shared.lock().unwrap();
                if t.generation != generation {
                    let _ = child.kill();
                    return;
                }
                for look in &looks {
                    if t.map.get(look) == Some(&Tile::Pending) {
                        let out = cache.join(format!("{look}.jpg"));
                        if out.exists() {
                            t.map.insert(look.clone(), Tile::Ready(out));
                            t.done += 1;
                            progressed = true;
                        } else if finished {
                            t.map.insert(look.clone(), Tile::Failed);
                        }
                    }
                }
                if finished {
                    t.running = false;
                    let failed = t.map.values().filter(|v| **v == Tile::Failed).count();
                    if failed > 0 {
                        t.error = Some(format!("{failed} tiles failed to render"));
                    }
                }
            }
            if progressed || finished {
                ctx.request_repaint();
            }
            if finished {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    });
}

/// Starts the sharp pass: `looks` (the selected one and the base) at
/// `edge` pixels into the photo's `large/` cache folder. Cached files are
/// ready at once; a newer call or a new photo orphans this one. A look
/// that fails stays [`Tile::Failed`], and the window keeps its 560 px
/// tile — sharpness is an upgrade, never a condition.
#[allow(clippy::too_many_arguments)]
pub fn spawn_large(
    shared: Arc<Mutex<Tiles>>,
    ctx: eframe::egui::Context,
    app_bin: PathBuf,
    data_dir: PathBuf,
    presets_dir: PathBuf,
    looks: Vec<String>,
    photo: PathBuf,
    edge: u32,
    fingerprint: String,
) {
    let generation = {
        let mut t = shared.lock().unwrap();
        // The small pass owns `photo`; a mismatch means the window is
        // about to re-sync, and this call is already stale.
        if t.photo.as_ref() != Some(&photo) {
            return;
        }
        t.large_generation += 1;
        t.large_running = true;
        for look in &looks {
            if !matches!(t.large.get(look), Some(Tile::Ready(_))) {
                t.large.insert(look.clone(), Tile::Pending);
            }
        }
        t.large_generation
    };
    std::thread::spawn(move || {
        let cache = cache_dir(&data_dir, &photo, &fingerprint).join("large");
        let _ = std::fs::create_dir_all(&cache);
        let mut jobs = Vec::new();
        {
            let mut t = shared.lock().unwrap();
            if t.large_generation != generation {
                return;
            }
            for look in &looks {
                let out = cache.join(format!("{look}.jpg"));
                if out.exists() {
                    t.large.insert(look.clone(), Tile::Ready(out));
                } else if t.large.get(look) == Some(&Tile::Pending) {
                    jobs.push(serde_json::json!({
                        "xmp": presets_dir.join(format!("{look}.xmp")),
                        "output": out,
                    }));
                }
            }
        }
        ctx.request_repaint();
        let finish = |error: bool| {
            let mut t = shared.lock().unwrap();
            if t.large_generation != generation {
                return;
            }
            if error {
                for look in &looks {
                    if t.large.get(look) == Some(&Tile::Pending) {
                        t.large.insert(look.clone(), Tile::Failed);
                    }
                }
            }
            t.large_running = false;
        };
        if jobs.is_empty() {
            finish(false);
            return;
        }
        let jobs_path = cache.join("jobs.json");
        if std::fs::write(&jobs_path, serde_json::to_vec(&jobs).unwrap_or_default()).is_err() {
            finish(true);
            return;
        }
        let mut child = match std::process::Command::new(&app_bin)
            .arg("render-batch")
            .arg(&photo)
            .arg(&jobs_path)
            .arg("--preview-edge")
            .arg(edge.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => {
                finish(true);
                return;
            }
        };
        loop {
            let finished = matches!(child.try_wait(), Ok(Some(_)));
            let mut progressed = false;
            {
                let mut t = shared.lock().unwrap();
                if t.large_generation != generation {
                    let _ = child.kill();
                    return;
                }
                for look in &looks {
                    if t.large.get(look) == Some(&Tile::Pending) {
                        let out = cache.join(format!("{look}.jpg"));
                        if out.exists() {
                            t.large.insert(look.clone(), Tile::Ready(out));
                            progressed = true;
                        } else if finished {
                            t.large.insert(look.clone(), Tile::Failed);
                        }
                    }
                }
                if finished {
                    t.large_running = false;
                }
            }
            if progressed || finished {
                ctx.request_repaint();
            }
            if finished {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    });
}

/// A tile file for the worker to open off the UI thread.
pub struct DecodeJob {
    /// The texture key the window files the image under: the look's name,
    /// or `large/{look}` for the sharp pass.
    pub key: String,
    pub path: PathBuf,
    /// Also reduce the tile to a print-value grid — the base tile wants
    /// one, so the stage's hover can read scene stops under the pointer.
    pub luma: bool,
}

/// What the decode worker sends back.
pub enum DecodeOut {
    Image {
        key: String,
        path: PathBuf,
        image: eframe::egui::ColorImage,
        luma: Option<LumaMap>,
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
        let step = (rgba.width().max(rgba.height())).div_ceil(Self::EDGE).max(1);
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
                let size = [rgba.width() as usize, rgba.height() as usize];
                (
                    eframe::egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
                    luma,
                )
            });
            let result = match decoded {
                Some((image, luma)) => DecodeOut::Image {
                    key: job.key,
                    path: job.path,
                    image,
                    luma,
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
