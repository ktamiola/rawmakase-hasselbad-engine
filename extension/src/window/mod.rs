//! The Film Magazine window: browse the films on your own photo, read
//! their properties, load one into RAWmakase.
//!
//! The darkroom layout: the photo large on a neutral stage (a divider
//! wipes to the rendering without film, Space holds it), a filmstrip of
//! every film along the bottom, and an inspector with the film's story,
//! the film-back slot and the morphing tone response at the right.
//! Drawn in RAWmakase's own greys, spacing and type sizes so it reads as
//! part of the app; the invented details are the film-back status slot —
//! white when a film is loaded, signal-red when none is, like the
//! reminder slot on a Hasselblad magazine — and one accent color per
//! film. Film tiles are the open photo at default development plus the
//! film preset, rendered by the app's own headless renderer and cached;
//! the stage sharpens the selected film on demand.

mod filmstrip;
mod inspector;
mod stage;
mod theme;

use crate::appctl::{AppState, Control, Unreachable};
use crate::tiles::{self, Tile, Tiles};
use eframe::egui::{self, CornerRadius, Sense, Stroke, StrokeKind, Vec2};
use hb_film::manifest::{Manifest, ManifestFilm};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use theme::{apply_theme, text, tone};

/// The sharp pass's long edge: enough for the stage on a retina display.
const LARGE_EDGE: u32 = 2048;
/// How long a selection must settle before its sharp render starts.
const LARGE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(250);
/// How many sharp textures stay in memory (about 12 MB each).
const LARGE_TEXTURES: usize = 6;

pub struct Options {
    pub assets: PathBuf,
    pub app_bin: PathBuf,
    pub data_dir: PathBuf,
    pub dev: Dev,
}

/// Development-only switches (never set by the extension): `shot` writes
/// a PNG of the window once it settles and closes it, and the rest stage
/// the state to photograph — a film, a filter variant, a wipe position,
/// a window size.
#[derive(Default, Clone)]
pub struct Dev {
    pub shot: Option<PathBuf>,
    pub select: Option<String>,
    pub filter: Option<usize>,
    pub wipe: Option<f32>,
    pub size: Option<[f32; 2]>,
}

/// What the poll thread learned last.
#[derive(Default, Clone)]
struct Poll {
    checked_once: bool,
    unreachable: Option<Unreachable>,
    state: Option<AppState>,
    /// The app's preset groups; `None` until read (or still loading).
    groups: Option<Vec<String>>,
}

/// What keeps the window from browsing.
#[derive(Clone, PartialEq)]
enum Gate {
    Checking,
    ScriptingOff,
    NotRunning,
    Error(String),
    NotInstalled,
    RestartNeeded,
    NoPhoto,
    Ready,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GrainChoice {
    Off,
    G6x6,
    G35,
}

impl GrainChoice {
    const ALL: [Self; 3] = [Self::Off, Self::G6x6, Self::G35];
    fn title(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::G6x6 => "6x6",
            Self::G35 => "35mm",
        }
    }
}

/// A film loaded through this window (the app itself only tells us the
/// preset name, so the grain choice is remembered here).
#[derive(Clone)]
struct Loaded {
    film_id: String,
    look: String,
    grain: GrainChoice,
}

pub fn run(opts: Options) -> eframe::Result<()> {
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Film Magazine — Hasselblad Engine")
            .with_inner_size(opts.dev.size.unwrap_or([1180.0, 780.0]))
            .with_min_inner_size([900.0, 620.0]),
        ..Default::default()
    };
    eprintln!("film window: starting event loop");
    let result = eframe::run_native(
        "Film Magazine — Hasselblad Engine",
        native,
        Box::new(move |cc| {
            eprintln!("film window: created");
            Ok(Box::new(FilmWindow::new(cc, opts)))
        }),
    );
    eprintln!("film window: event loop ended: {result:?}");
    result
}

struct FilmWindow {
    manifest: Result<Manifest, String>,
    /// A fingerprint of the baked assets, keying the tile cache.
    assets_fp: String,
    ctl: Arc<Control>,
    opts: Options,
    poll: Arc<Mutex<Poll>>,
    tiles: Arc<Mutex<Tiles>>,
    /// Tile decoding happens on a worker; jobs go in here…
    decode_tx: mpsc::Sender<tiles::DecodeJob>,
    /// …results land here, and become textures on the next frame.
    decoded: Arc<Mutex<Vec<tiles::DecodeOut>>>,
    /// Keys sent to the decoder and not back yet.
    queued: HashSet<String>,
    /// Textures by key: the look's name, or `large/{look}`.
    textures: HashMap<String, egui::TextureHandle>,
    /// Sharp texture keys, oldest first, for the memory budget.
    large_order: Vec<String>,
    /// The base tile as print values: what the stage's hover samples.
    base_luma: Option<tiles::LumaMap>,
    /// The look whose sharp render the stage wants, and since when (the
    /// debounce that keeps arrow-key browsing from rendering every stop).
    large_wanted_at: Option<(String, std::time::Instant)>,
    /// The stage's wipe and crossfade state.
    stage: stage::Stage,
    /// The tone under the stage's pointer, in scene stops, for the
    /// inspector's curve.
    hover_stops: Option<f32>,
    /// The tone curve as drawn, on its way to the selected film's.
    curve: inspector::CurveMorph,
    /// Set by keyboard navigation: the filmstrip brings the selected
    /// frame into view, then clears this.
    scroll_to_selected: bool,
    selected: usize,
    /// The development screenshot: when the window settled, and whether
    /// the frame was already asked for.
    shot_settled_at: Option<f64>,
    shot_requested: bool,
    shot_deadline: std::time::Instant,
    /// Chosen filter variant per film id (index into `looks`).
    filters: HashMap<String, usize>,
    grain: GrainChoice,
    loaded: Arc<Mutex<Option<Loaded>>>,
    busy: Arc<Mutex<Option<String>>>,
    action_error: Arc<Mutex<Option<String>>>,
    installing: Arc<Mutex<bool>>,
    installed_this_run: Arc<Mutex<bool>>,
}

impl FilmWindow {
    fn new(cc: &eframe::CreationContext<'_>, opts: Options) -> Self {
        let ctx = cc.egui_ctx.clone();
        apply_theme(&ctx);
        let manifest =
            Manifest::load(&opts.assets.join("manifest.json")).map_err(|e| format!("{e:#}"));
        let assets_fp = std::fs::read(opts.assets.join("manifest.json"))
            .map(|b| hb_film::preset::uuid32(&String::from_utf8_lossy(&b)))
            .unwrap_or_default();
        let ctl = Arc::new(Control::new(opts.data_dir.clone()));
        let poll = Arc::new(Mutex::new(Poll::default()));
        spawn_poll(ctl.clone(), poll.clone(), ctx.clone());
        let (decode_tx, decoded) = tiles::spawn_decoder(ctx.clone());
        // The development switches stage their state up front.
        let mut selected = 0;
        let mut scroll_to_selected = false;
        let mut filters = HashMap::new();
        let mut stage = stage::Stage::default();
        if let Ok(m) = &manifest {
            if let Some(id) = &opts.dev.select {
                if let Some(ix) = m.films.iter().position(|f| &f.id == id) {
                    selected = ix;
                    scroll_to_selected = true;
                    if let Some(filter) = opts.dev.filter {
                        filters.insert(m.films[ix].id.clone(), filter);
                    }
                }
            }
        }
        if let Some(wipe) = opts.dev.wipe {
            stage.wipe = wipe.clamp(0.0, 1.0);
        }
        Self {
            manifest,
            assets_fp,
            ctl,
            opts,
            poll,
            tiles: Arc::new(Mutex::new(Tiles::default())),
            decode_tx,
            decoded,
            queued: HashSet::new(),
            textures: HashMap::new(),
            large_order: Vec::new(),
            base_luma: None,
            large_wanted_at: None,
            stage,
            hover_stops: None,
            curve: inspector::CurveMorph::new(),
            scroll_to_selected,
            selected,
            shot_settled_at: None,
            shot_requested: false,
            shot_deadline: std::time::Instant::now(),
            filters,
            grain: GrainChoice::G6x6,
            loaded: Arc::new(Mutex::new(None)),
            busy: Arc::new(Mutex::new(None)),
            action_error: Arc::new(Mutex::new(None)),
            installing: Arc::new(Mutex::new(false)),
            installed_this_run: Arc::new(Mutex::new(false)),
        }
    }

    fn gate(&self, manifest: &Manifest) -> Gate {
        let poll = self.poll.lock().unwrap().clone();
        if !poll.checked_once {
            return Gate::Checking;
        }
        match &poll.unreachable {
            Some(Unreachable::ScriptingOff) => return Gate::ScriptingOff,
            Some(Unreachable::NotRunning) => return Gate::NotRunning,
            Some(Unreachable::Error(e)) => return Gate::Error(e.clone()),
            None => {}
        }
        if let Some(groups) = &poll.groups {
            if !groups.iter().any(|g| g == &manifest.group) {
                let installed_now = *self.installed_this_run.lock().unwrap();
                let on_disk = self
                    .opts
                    .data_dir
                    .join("xmp-presets")
                    .join(&manifest.group)
                    .join(format!("{}.xmp", manifest.unload_preset))
                    .exists();
                return if installed_now || on_disk {
                    Gate::RestartNeeded
                } else {
                    Gate::NotInstalled
                };
            }
        }
        match &poll.state {
            Some(s) if s.mode == "develop" && s.loaded && s.photo.is_some() => Gate::Ready,
            _ => Gate::NoPhoto,
        }
    }

    /// The selected film.
    fn current_film<'m>(&self, manifest: &'m Manifest) -> &'m ManifestFilm {
        &manifest.films[self.selected.min(manifest.films.len() - 1)]
    }

    /// The selected film's look, with its chosen filter variant.
    fn current_look(&self, manifest: &Manifest) -> String {
        let film = self.current_film(manifest);
        let ix = (*self.filters.get(&film.id).unwrap_or(&0)).min(film.looks.len() - 1);
        film.looks[ix].look.clone()
    }

    /// The loaded film as the app reports it (our preset last applied),
    /// falling back to what this window remembers.
    fn loaded_film(&self, manifest: &Manifest) -> Option<Loaded> {
        let poll = self.poll.lock().unwrap();
        if let Some(state) = &poll.state {
            if let Some((name, group)) = &state.preset {
                // The state names the preset without its group today; our
                // look names are distinctive, so a name match is enough.
                if group == &manifest.group || group.is_empty() {
                    if name == &manifest.unload_preset || name == "Grain Off" {
                        if name == &manifest.unload_preset {
                            return None;
                        }
                    } else if let Some(film) = manifest
                        .films
                        .iter()
                        .find(|f| f.looks.iter().any(|l| &l.look == name))
                    {
                        let remembered = self.loaded.lock().unwrap().clone();
                        let grain = remembered
                            .filter(|l| l.look == *name)
                            .map(|l| l.grain)
                            .unwrap_or(GrainChoice::G6x6);
                        return Some(Loaded {
                            film_id: film.id.clone(),
                            look: name.clone(),
                            grain,
                        });
                    }
                }
            }
        }
        drop(poll);
        self.loaded.lock().unwrap().clone()
    }

    /// Loads `look` with the window's grain choice, as one action.
    fn load_film(
        &self,
        ctx: &egui::Context,
        manifest: &Manifest,
        film: &ManifestFilm,
        look: &str,
    ) {
        let mut presets = vec![(look.to_string(), manifest.group.clone())];
        match self.grain {
            GrainChoice::G6x6 => {}
            GrainChoice::G35 => presets.push((
                format!("{} · Grain 35mm", film.name),
                manifest.group.clone(),
            )),
            GrainChoice::Off => presets.push(("Grain Off".into(), manifest.group.clone())),
        }
        self.apply(
            ctx,
            presets,
            Some(Loaded {
                film_id: film.id.clone(),
                look: look.to_string(),
                grain: self.grain,
            }),
        );
    }

    fn apply(&self, ctx: &egui::Context, presets: Vec<(String, String)>, loaded: Option<Loaded>) {
        let ctl = self.ctl.clone();
        let busy = self.busy.clone();
        let error = self.action_error.clone();
        let loaded_slot = self.loaded.clone();
        let ctx = ctx.clone();
        *busy.lock().unwrap() = Some(match &loaded {
            Some(l) => format!("Loading {}…", l.look),
            None => "Unloading…".into(),
        });
        *error.lock().unwrap() = None;
        std::thread::spawn(move || {
            let mut failed = None;
            for (name, group) in &presets {
                if let Err(e) = ctl.apply_preset(name, group) {
                    failed = Some(match e {
                        Unreachable::Error(e) => e,
                        Unreachable::NotRunning => "the app stopped answering".into(),
                        Unreachable::ScriptingOff => "scripting was turned off".into(),
                    });
                    break;
                }
            }
            match failed {
                Some(e) => *error.lock().unwrap() = Some(format!("Load failed: {e}")),
                None => *loaded_slot.lock().unwrap() = loaded,
            }
            *busy.lock().unwrap() = None;
            ctx.request_repaint();
        });
    }

    fn install(&self, ctx: &egui::Context, manifest: &Manifest) {
        let assets = self.opts.assets.clone();
        let app = self.opts.app_bin.clone();
        let data = self.opts.data_dir.clone();
        let group = manifest.group.clone();
        let installing = self.installing.clone();
        let done = self.installed_this_run.clone();
        let error = self.action_error.clone();
        let ctx = ctx.clone();
        *installing.lock().unwrap() = true;
        std::thread::spawn(move || {
            let result = (|| -> Result<(), String> {
                let dst = data.join("xmp-presets").join(&group);
                std::fs::create_dir_all(&dst).map_err(|e| e.to_string())?;
                for entry in std::fs::read_dir(assets.join("presets")).map_err(|e| e.to_string())? {
                    let entry = entry.map_err(|e| e.to_string())?;
                    if entry.path().extension().and_then(|e| e.to_str()) == Some("xmp") {
                        std::fs::copy(entry.path(), dst.join(entry.file_name()))
                            .map_err(|e| e.to_string())?;
                    }
                }
                // A previous install's look files go first, or changed
                // cubes would import under renamed looks.
                hb_film::preset::remove_installed_looks(&data, &group)
                    .map_err(|e| e.to_string())?;
                let looks = assets.join("looks").join(&group);
                let status = std::process::Command::new(&app)
                    .arg("import-profiles")
                    .arg(&looks)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map_err(|e| e.to_string())?;
                if !status.success() {
                    return Err("the app's profile importer refused the looks".into());
                }
                Ok(())
            })();
            match result {
                Ok(()) => *done.lock().unwrap() = true,
                Err(e) => *error.lock().unwrap() = Some(format!("Install failed: {e}")),
            }
            *installing.lock().unwrap() = false;
            ctx.request_repaint();
        });
    }

    /// Starts (or restarts) the tile renders when the photo changed.
    fn sync_tiles(&mut self, ctx: &egui::Context, manifest: &Manifest) {
        let photo = {
            let poll = self.poll.lock().unwrap();
            match &poll.state {
                Some(s) => match &s.photo {
                    Some((_, p)) => p.clone(),
                    None => return,
                },
                None => return,
            }
        };
        {
            let t = self.tiles.lock().unwrap();
            if t.photo.as_ref() == Some(&photo) {
                return;
            }
        }
        // A new photo: nothing shown so far applies to it. The wipe
        // divider stays where the user put it — only the crossfade
        // state belongs to the old photo.
        self.textures.clear();
        self.queued.clear();
        self.large_order.clear();
        self.base_luma = None;
        self.large_wanted_at = None;
        self.stage = self.stage.for_new_photo();
        self.hover_stops = None;
        let mut looks: Vec<String> = manifest
            .films
            .iter()
            .flat_map(|f| f.looks.iter().map(|l| l.look.clone()))
            .collect();
        looks.push(manifest.unload_preset.clone());
        tiles::spawn(
            self.tiles.clone(),
            ctx.clone(),
            self.opts.app_bin.clone(),
            self.opts.data_dir.clone(),
            self.opts.assets.join("presets"),
            looks,
            photo,
            560,
            self.assets_fp.clone(),
        );
    }

    /// Starts the sharp render once the selection has settled on a look
    /// whose large tile isn't rendered (or rendering) yet. The base
    /// rendering comes along: the stage's wipe needs both sides sharp.
    fn sync_large(&mut self, ctx: &egui::Context, manifest: &Manifest) {
        let look = self.current_look(manifest);
        match &self.large_wanted_at {
            Some((wanted, _)) if *wanted == look => {}
            _ => self.large_wanted_at = Some((look.clone(), std::time::Instant::now())),
        }
        let elapsed = self.large_wanted_at.as_ref().unwrap().1.elapsed();
        if elapsed < LARGE_DEBOUNCE {
            ctx.request_repaint_after(LARGE_DEBOUNCE - elapsed);
            return;
        }
        let (photo, missing) = {
            let t = self.tiles.lock().unwrap();
            // The sharp pass waits its turn: the 560 px set and any
            // earlier sharp render keep the renderer to themselves.
            if t.running || t.large_running {
                return;
            }
            let Some(photo) = t.photo.clone() else {
                return;
            };
            let missing: Vec<String> = [look.as_str(), manifest.unload_preset.as_str()]
                .iter()
                .filter(|l| !t.large.contains_key(**l))
                .map(|l| l.to_string())
                .collect();
            (photo, missing)
        };
        if missing.is_empty() {
            return;
        }
        tiles::spawn_large(
            self.tiles.clone(),
            ctx.clone(),
            self.opts.app_bin.clone(),
            self.opts.data_dir.clone(),
            self.opts.assets.join("presets"),
            missing,
            photo,
            LARGE_EDGE,
            self.assets_fp.clone(),
        );
    }

    /// Sends rendered tiles without textures to the decode worker: every
    /// 560 px tile, and the sharp tiles the stage is showing.
    fn queue_decodes(&mut self, manifest: &Manifest) {
        let jobs: Vec<tiles::DecodeJob> = {
            let t = self.tiles.lock().unwrap();
            let mut jobs = Vec::new();
            for (look, tile) in &t.map {
                if let Tile::Ready(path) = tile {
                    if !self.textures.contains_key(look) && !self.queued.contains(look) {
                        jobs.push(tiles::DecodeJob {
                            key: look.clone(),
                            path: path.clone(),
                            // The base tile doubles as the hover's
                            // print-value map.
                            luma: look == &manifest.unload_preset,
                        });
                    }
                }
            }
            for look in [self.current_look(manifest), manifest.unload_preset.clone()] {
                if let Some(Tile::Ready(path)) = t.large.get(&look) {
                    let key = format!("large/{look}");
                    if !self.textures.contains_key(&key) && !self.queued.contains(&key) {
                        jobs.push(tiles::DecodeJob {
                            key,
                            path: path.clone(),
                            luma: false,
                        });
                    }
                }
            }
            jobs
        };
        for job in jobs {
            self.queued.insert(job.key.clone());
            let _ = self.decode_tx.send(job);
        }
    }

    /// Turns finished decodes into textures; a failed decode deletes the
    /// cache file, and a sharp tile gets rendered once more.
    fn drain_decoded(&mut self, ctx: &egui::Context, manifest: &Manifest) {
        let results: Vec<tiles::DecodeOut> = std::mem::take(&mut *self.decoded.lock().unwrap());
        for result in results {
            match result {
                tiles::DecodeOut::Image {
                    key,
                    path,
                    image,
                    luma,
                } => {
                    self.queued.remove(&key);
                    // A stale decode — the photo changed under it — never
                    // becomes a texture.
                    if !self.tile_current(&key, &path) {
                        continue;
                    }
                    if let Some(map) = luma {
                        self.base_luma = Some(map);
                    }
                    let handle = ctx.load_texture(&key, image, egui::TextureOptions::LINEAR);
                    self.textures.insert(key.clone(), handle);
                    if key.starts_with("large/") {
                        self.large_order.retain(|k| k != &key);
                        self.large_order.push(key);
                        self.evict_large(manifest);
                    }
                }
                tiles::DecodeOut::Failed { key, path } => {
                    self.queued.remove(&key);
                    // An unreadable cache file goes away; a sharp tile is
                    // rendered once more, a 560 px tile stays failed (the
                    // next photo visit renders it afresh).
                    let _ = std::fs::remove_file(&path);
                    let mut t = self.tiles.lock().unwrap();
                    match key.strip_prefix("large/") {
                        Some(look) => {
                            if t.large_retried.insert(look.to_string()) {
                                t.large.remove(look);
                            } else {
                                t.large.insert(look.to_string(), Tile::Failed);
                            }
                        }
                        None => {
                            t.map.insert(key, Tile::Failed);
                        }
                    }
                }
            }
        }
    }

    /// The development screenshot: once the window settles (gate decided,
    /// stage sharp, animations done) — or after 120 s regardless — ask the
    /// viewport for a frame, write it as PNG, and close.
    fn dev_shot(&mut self, ctx: &egui::Context, manifest: &Manifest, gate: &Gate) {
        let Some(path) = self.opts.dev.shot.clone() else {
            return;
        };
        // The frame came back: write it and leave.
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let [w, h] = image.size;
            let saved = image::RgbaImage::from_raw(w as u32, h as u32, image.as_raw().to_vec())
                .ok_or_else(|| "frame has the wrong size".to_string())
                .and_then(|img| img.save(&path).map_err(|e| e.to_string()));
            match saved {
                Ok(()) => eprintln!("film window: screenshot written to {}", path.display()),
                Err(e) => eprintln!("film window: screenshot failed: {e}"),
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.shot_requested {
            return;
        }
        let settled = match gate {
            Gate::Checking => false,
            Gate::Ready => {
                let look = self.current_look(manifest);
                let t = self.tiles.lock().unwrap();
                !t.running
                    && !t.large_running
                    && self.textures.contains_key(&format!("large/{look}"))
            }
            _ => true,
        } || self.shot_deadline.elapsed() > std::time::Duration::from_secs(120);
        let now = ctx.input(|i| i.time);
        match self.shot_settled_at {
            None if settled => {
                self.shot_settled_at = Some(now);
                ctx.request_repaint_after(std::time::Duration::from_millis(900));
            }
            // Settled for most of a second: animations are done.
            Some(since) if settled && now - since > 0.8 => {
                self.shot_requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                    egui::UserData::default(),
                ));
            }
            Some(_) if !settled => self.shot_settled_at = None,
            _ => {}
        }
    }

    /// Left and Right change film, Enter loads — unless a control has
    /// keyboard focus, whose keys they are then.
    fn keyboard(&mut self, ctx: &egui::Context, manifest: &Manifest) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (left, right, enter) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Enter),
            )
        });
        if left && self.selected > 0 {
            self.selected -= 1;
            self.scroll_to_selected = true;
        }
        if right && self.selected + 1 < manifest.films.len() {
            self.selected += 1;
            self.scroll_to_selected = true;
        }
        if enter && self.busy.lock().unwrap().is_none() {
            let film = self.current_film(manifest).clone();
            let look = self.current_look(manifest);
            self.load_film(ctx, manifest, &film, &look);
        }
    }

    /// Whether `key`'s tile still points at `path`.
    fn tile_current(&self, key: &str, path: &Path) -> bool {
        let t = self.tiles.lock().unwrap();
        match key.strip_prefix("large/") {
            Some(look) => matches!(t.large.get(look), Some(Tile::Ready(p)) if p == path),
            None => matches!(t.map.get(key), Some(Tile::Ready(p)) if p == path),
        }
    }

    /// Keeps the sharp textures within [`LARGE_TEXTURES`], never evicting
    /// the two the stage is showing.
    fn evict_large(&mut self, manifest: &Manifest) {
        let keep = [
            format!("large/{}", self.current_look(manifest)),
            format!("large/{}", manifest.unload_preset),
        ];
        while self.large_order.len() > LARGE_TEXTURES {
            let Some(pos) = self.large_order.iter().position(|k| !keep.contains(k)) else {
                break;
            };
            let key = self.large_order.remove(pos);
            self.textures.remove(&key);
        }
    }
}

fn spawn_poll(ctl: Arc<Control>, poll: Arc<Mutex<Poll>>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let mut tick = 0u64;
        loop {
            let state = ctl.state();
            let groups = if tick.is_multiple_of(4) {
                match ctl.preset_groups() {
                    Ok(g) => Some(g),
                    Err(_) => Some(None),
                }
            } else {
                None
            };
            {
                let mut p = poll.lock().unwrap();
                p.checked_once = true;
                match state {
                    Ok(s) => {
                        p.unreachable = None;
                        p.state = Some(s);
                    }
                    Err(e) => {
                        p.unreachable = Some(e);
                        p.state = None;
                    }
                }
                if let Some(g) = groups {
                    p.groups = g;
                }
            }
            ctx.request_repaint();
            tick += 1;
            std::thread::sleep(std::time::Duration::from_millis(1500));
        }
    });
}

impl eframe::App for FilmWindow {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let manifest = match &self.manifest {
            Ok(m) => m.clone(),
            Err(e) => {
                let e = e.clone();
                egui::CentralPanel::no_frame()
                    .frame(egui::Frame::NONE.fill(tone::gray(15)))
                    .show(root, |ui| {
                        state_card(ui, "Film assets missing", &e, None);
                    });
                return;
            }
        };
        let gate = self.gate(&manifest);
        if gate == Gate::Ready {
            self.sync_tiles(&ctx, &manifest);
            self.sync_large(&ctx, &manifest);
            self.queue_decodes(&manifest);
            self.drain_decoded(&ctx, &manifest);
        }
        self.selected = self.selected.min(manifest.films.len().saturating_sub(1));

        egui::Panel::top("header")
            .exact_size(38.0)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(tone::gray(26)))
            .show(root, |ui| self.header(ui, &manifest));
        egui::Panel::bottom("status")
            .exact_size(24.0)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(tone::gray(26)))
            .show(root, |ui| self.status_strip(ui, &gate));

        if gate == Gate::Ready {
            self.keyboard(&ctx, &manifest);
            let loaded = self.loaded_film(&manifest);
            egui::Panel::bottom("filmstrip")
                .exact_size(filmstrip::HEIGHT)
                .show_separator_line(false)
                .frame(egui::Frame::NONE.fill(tone::gray(15)))
                .show(root, |ui| {
                    self.filmstrip_ui(ui, &manifest, loaded.as_ref());
                    let rect = ui.max_rect();
                    ui.painter()
                        .hline(rect.x_range(), rect.top(), Stroke::new(1.0, tone::gray(32)));
                });
            egui::Panel::right("inspector")
                .exact_size(inspector::WIDTH)
                .show_separator_line(false)
                .frame(egui::Frame::NONE.fill(tone::gray(22)))
                .show(root, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("detail")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            egui::Frame::NONE
                                .inner_margin(egui::Margin::symmetric(16, 12))
                                .show(ui, |ui| {
                                    self.inspector_ui(ui, &ctx, &manifest, loaded.as_ref())
                                });
                        });
                    let rect = ui.max_rect();
                    ui.painter()
                        .vline(rect.left(), rect.y_range(), Stroke::new(1.0, tone::gray(15)));
                });
            egui::CentralPanel::no_frame()
                .frame(egui::Frame::NONE.fill(tone::gray(15)))
                .show(root, |ui| self.stage_ui(ui, &manifest));
        } else {
            egui::CentralPanel::no_frame()
                .frame(egui::Frame::NONE.fill(tone::gray(15)))
                .show(root, |ui| self.gate_card(ui, &ctx, &manifest, &gate));
        }
        self.dev_shot(&ctx, &manifest, &gate);
    }
}

impl FilmWindow {
    fn header(&self, ui: &mut egui::Ui, manifest: &Manifest) {
        ui.horizontal_centered(|ui| {
            ui.add_space(16.0);
            ui.label(
                egui::RichText::new("FILM MAGAZINE")
                    .size(text::LABEL)
                    .strong()
                    .color(tone::gray(236)),
            );
            ui.label(
                egui::RichText::new(format!(
                    "· Hasselblad Engine · {} simulated films",
                    manifest.films.len()
                ))
                .size(text::SMALL)
                .color(tone::gray(140)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(16.0);
                let poll = self.poll.lock().unwrap();
                if let Some(state) = &poll.state {
                    if let Some((_, path)) = &state.photo {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        ui.label(
                            egui::RichText::new(name)
                                .size(text::SMALL)
                                .color(tone::gray(170)),
                        );
                        ui.label(
                            egui::RichText::new("PHOTO")
                                .size(text::MICRO)
                                .color(tone::gray(125)),
                        );
                    }
                }
            });
        });
        let rect = ui.max_rect();
        ui.painter().hline(
            rect.x_range(),
            rect.bottom(),
            Stroke::new(1.0, tone::gray(15)),
        );
    }

    fn status_strip(&self, ui: &mut egui::Ui, gate: &Gate) {
        ui.horizontal_centered(|ui| {
            ui.add_space(16.0);
            let (color, label) = match gate {
                Gate::Ready => (egui::Color32::from_rgb(120, 180, 130), "Connected"),
                Gate::Checking => (tone::gray(125), "Checking…"),
                Gate::NoPhoto => (tone::WARNING, "No photo open"),
                Gate::RestartNeeded => (tone::WARNING, "Restart needed"),
                Gate::NotInstalled => (tone::WARNING, "Films not installed"),
                _ => (tone::DANGER, "Not connected"),
            };
            let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 3.0, color);
            ui.label(
                egui::RichText::new(label)
                    .size(text::MICRO)
                    .color(tone::gray(140)),
            );
            if let Some(busy) = self.busy.lock().unwrap().clone() {
                ui.label(
                    egui::RichText::new(busy)
                        .size(text::MICRO)
                        .color(tone::gray(170)),
                );
            } else if let Some(err) = self.action_error.lock().unwrap().clone() {
                ui.label(
                    egui::RichText::new(err)
                        .size(text::MICRO)
                        .color(tone::DANGER),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(16.0);
                let t = self.tiles.lock().unwrap();
                if t.running {
                    ui.label(
                        egui::RichText::new(format!("Rendering tiles {} of {}", t.done, t.total))
                            .size(text::MICRO)
                            .color(tone::gray(140)),
                    );
                    ui.add(egui::Spinner::new().size(10.0));
                } else if t.large_running {
                    ui.label(
                        egui::RichText::new("Sharpening preview…")
                            .size(text::MICRO)
                            .color(tone::gray(140)),
                    );
                    ui.add(egui::Spinner::new().size(10.0));
                } else if let Some(e) = &t.error {
                    ui.label(
                        egui::RichText::new(e)
                            .size(text::MICRO)
                            .color(tone::WARNING),
                    );
                }
            });
        });
    }

    fn gate_card(&self, ui: &mut egui::Ui, ctx: &egui::Context, manifest: &Manifest, gate: &Gate) {
        let installing = *self.installing.lock().unwrap();
        let (title, message, action): (&str, String, Option<&str>) = match gate {
            Gate::Checking => ("Looking for RAWmakase", "One moment.".into(), None),
            Gate::ScriptingOff => (
                "Scripting is off",
                "Turn on Preferences > General > Scripting > “Allow local scripts and \
                 applications” in RAWmakase, then restart it. This window talks to the app \
                 over its local control socket."
                    .into(),
                None,
            ),
            Gate::NotRunning => (
                "RAWmakase isn't answering",
                "Start RAWmakase, then come back here. The window reconnects by itself.".into(),
                None,
            ),
            Gate::Error(e) => ("The app refused", e.clone(), None),
            Gate::NotInstalled => (
                "The films aren't installed yet",
                format!(
                    "Install copies {} looks and {} presets into your RAWmakase library \
                     (group “{}”). Nothing changes any photo.",
                    manifest.films.iter().map(|f| f.looks.len()).sum::<usize>() + 1,
                    manifest.films.len() * 3 + 2,
                    manifest.group
                ),
                if installing {
                    None
                } else {
                    Some("Install films")
                },
            ),
            Gate::RestartNeeded => (
                "Restart RAWmakase once",
                "The films are installed, but the app only reads looks and presets when it \
                 starts. Quit RAWmakase and open it again; this window picks it up."
                    .into(),
                None,
            ),
            Gate::NoPhoto => (
                "No photo open",
                "Open a photo in Develop; the films then show on that photo.".into(),
                None,
            ),
            Gate::Ready => unreachable!(),
        };
        ui.centered_and_justified(|ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.30);
                state_card_inner(ui, title, &message, action, installing, || {
                    self.install(ctx, manifest)
                });
            });
        });
    }
}

fn state_card(ui: &mut egui::Ui, title: &str, message: &str, action: Option<&str>) {
    ui.centered_and_justified(|ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.30);
            state_card_inner(ui, title, message, action, false, || {});
        });
    });
}

fn state_card_inner(
    ui: &mut egui::Ui,
    title: &str,
    message: &str,
    action: Option<&str>,
    busy: bool,
    on_action: impl FnOnce(),
) {
    egui::Frame::NONE
        .fill(tone::gray(26))
        .stroke(Stroke::new(1.0, tone::gray(52)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(28, 24))
        .show(ui, |ui| {
            ui.set_max_width(400.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new("FILM MAGAZINE")
                        .size(text::MICRO)
                        .color(tone::gray(125)),
                );
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(title)
                        .size(text::TITLE)
                        .strong()
                        .color(tone::gray(236)),
                );
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(message)
                        .size(text::SMALL)
                        .color(tone::gray(170)),
                );
                if busy {
                    ui.add_space(10.0);
                    ui.add(egui::Spinner::new().size(16.0));
                }
                if let Some(action) = action {
                    ui.add_space(14.0);
                    let b = ui.add(
                        egui::Button::new(
                            egui::RichText::new(action)
                                .size(text::BODY)
                                .color(tone::gray(250)),
                        )
                        .fill(tone::ACCENT)
                        .min_size(Vec2::new(150.0, 28.0)),
                    );
                    if b.hovered() {
                        ui.painter().rect_stroke(
                            b.rect,
                            4.0,
                            Stroke::new(1.0, tone::ACCENT_HOVER),
                            StrokeKind::Inside,
                        );
                    }
                    if b.clicked() {
                        on_action();
                    }
                }
            });
        });
}
