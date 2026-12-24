//! Film tiles: the open photo rendered once per look through the app's own
//! headless renderer (`rawmakase render-batch`, which decodes once and
//! renders every job from that), cached per photo under the extension's
//! data folder. Tiles show the photo at default development plus the film
//! preset — the window says so.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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
        t.generation
    };
    std::thread::spawn(move || {
        let cache = data_dir
            .join("extension-data/dev.tamiola.hasselblad-engine/film-tiles")
            .join(cache_key(&photo, &fingerprint));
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
