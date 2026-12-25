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
//! film. Film tiles are the open photo with its current edit plus the
//! film, from the app's own headless renderer, and follow every edit;
//! the stage sharpens the selected film on demand.

mod badge;
mod contact;
mod filmstrip;
mod inspector;
mod logos;
mod prefs;
mod stage;
mod theme;

use crate::appctl::{AppState, Control, Unreachable};
use crate::tiles::{self, Tile, Tiles};
use eframe::egui::{self, CornerRadius, Rangef, Sense, Stroke, StrokeKind, Vec2};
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
/// a window size, a view, controls, a pinned compare film.
#[derive(Default, Clone)]
pub struct Dev {
    pub shot: Option<PathBuf>,
    pub select: Option<String>,
    pub filter: Option<usize>,
    pub wipe: Option<f32>,
    pub size: Option<[f32; 2]>,
    /// Strength in percent (25, 50, 75, 100).
    pub strength: Option<u32>,
    /// Grain tag: "6x6", "35" or "off".
    pub grain: Option<String>,
    /// "stage" or "contact".
    pub view: Option<String>,
    /// Browse filter tag: "all", "color", "slide", "bw" or "fav".
    pub browse: Option<String>,
    /// A film id to pin as the compare side.
    pub compare: Option<String>,
    /// The filmstrip's height in points.
    pub strip: Option<f32>,
    /// Film ids to mark favorite, comma-separated.
    pub fav: Option<String>,
    /// Skip the install-side gates (the films must still render, so the
    /// assets must be real); staging screenshots of unreleased assets.
    pub assume_ready: bool,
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
    /// The library holds an earlier version's films.
    Outdated,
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
    /// A short stable tag for cache keys and preferences.
    fn tag(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::G6x6 => "6x6",
            Self::G35 => "35",
        }
    }
    fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "off" => Some(Self::Off),
            "6x6" => Some(Self::G6x6),
            "35" | "35mm" => Some(Self::G35),
            _ => None,
        }
    }
    /// The grain slider values this choice means for `film`.
    fn settings(self, film: &ManifestFilm) -> hb_film::grain::GrainSettings {
        match self {
            Self::Off => hb_film::grain::OFF,
            Self::G6x6 => (&film.grain.g6x6).into(),
            Self::G35 => (&film.grain.g35).into(),
        }
    }
}

/// What the central panel shows: the stage, or the contact sheet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Stage,
    Contact,
}

/// The browse filter: which films the contact sheet shows and the arrow
/// keys walk.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Browse {
    All,
    Color,
    Slide,
    Bw,
    Favorites,
}

impl Browse {
    const ALL: [Self; 5] = [
        Self::All,
        Self::Color,
        Self::Slide,
        Self::Bw,
        Self::Favorites,
    ];
    fn title(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Color => "Color",
            Self::Slide => "Slide",
            Self::Bw => "B&W",
            Self::Favorites => "Favorites",
        }
    }
    fn tag(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Color => "color",
            Self::Slide => "slide",
            Self::Bw => "bw",
            Self::Favorites => "fav",
        }
    }
    fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.tag() == tag)
    }
    fn admits(self, film: &ManifestFilm, favorites: &HashSet<String>) -> bool {
        match self {
            Self::All => true,
            Self::Color => film.kind == "color-negative",
            Self::Slide => film.kind == "slide",
            Self::Bw => film.kind == "bw",
            Self::Favorites => favorites.contains(&film.id),
        }
    }
}

/// The film pinned to the wipe's left side: compare film against film
/// instead of against the bare rendering.
#[derive(Clone, PartialEq)]
struct Compare {
    film_id: String,
    look: String,
}

/// A film loaded through this window (the app itself only tells us the
/// preset name, so the grain and strength are remembered here and
/// reconciled with what the app reports).
#[derive(Clone)]
struct Loaded {
    film_id: String,
    look: String,
    grain: GrainChoice,
    /// In percent; 100 is the film preset itself.
    strength: u32,
}

/// The cache and texture key of a look rendered at a strength with a
/// grain choice; the plain look name when they are the defaults, so
/// existing caches stay valid.
fn spec_key(look: &str, strength: u32, grain: GrainChoice) -> String {
    if strength == 100 && grain == GrainChoice::G6x6 {
        look.to_string()
    } else {
        format!("{look} ~s{strength}~g{}", grain.tag())
    }
}

/// The look a [`spec_key`] renders.
fn spec_look(key: &str) -> &str {
    key.split(" ~s").next().unwrap_or(key)
}

/// The film whose looks include `look`.
fn film_of_look<'m>(manifest: &'m Manifest, look: &str) -> Option<&'m ManifestFilm> {
    manifest
        .films
        .iter()
        .find(|f| f.looks.iter().any(|l| l.look == look))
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
    /// Textures of the photo's previous edit, shown until replaced.
    stale: HashSet<String>,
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
    /// Look strength in percent: 25, 50, 75 or 100.
    strength: u32,
    view: View,
    browse: Browse,
    favorites: HashSet<String>,
    /// The film pinned to the wipe's left side, if any.
    compare: Option<Compare>,
    /// The maker marks, rasterized on demand.
    logos: logos::Logos,
    /// Where the window's preferences live, and what was last written
    /// (so unchanged frames write nothing).
    prefs_path: PathBuf,
    prefs_last: prefs::Prefs,
    /// The strip's height in points; 0 until someone drags it, meaning
    /// "follow the window".
    strip_height: f32,
    /// The EI dial's in-flight write, so it isn't sent twice.
    setting_exposure: Arc<Mutex<bool>>,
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
        theme::install_fonts(&ctx);
        let manifest =
            Manifest::load(&opts.assets.join("manifest.json")).map_err(|e| format!("{e:#}"));
        let assets_fp = hb_film::preset::assets_fingerprint(&opts.assets);
        let ctl = Arc::new(Control::new(opts.data_dir.clone()));
        let poll = Arc::new(Mutex::new(Poll::default()));
        spawn_poll(ctl.clone(), poll.clone(), ctx.clone());
        let (decode_tx, decoded) = tiles::spawn_decoder(ctx.clone());
        // What the window remembered last time.
        let prefs_path = prefs::path(&opts.data_dir);
        let saved = prefs::load(&prefs_path);
        let mut strength = if [25, 50, 75, 100].contains(&saved.strength) {
            saved.strength
        } else {
            100
        };
        let mut grain = GrainChoice::from_tag(&saved.grain).unwrap_or(GrainChoice::G6x6);
        let mut view = if saved.view == "contact" {
            View::Contact
        } else {
            View::Stage
        };
        let mut browse = Browse::from_tag(&saved.browse).unwrap_or(Browse::All);
        let mut favorites: HashSet<String> = saved.favorites.iter().cloned().collect();
        let mut strip_height = saved.strip_height;
        // The development switches stage their state up front.
        let mut selected = 0;
        let mut scroll_to_selected = false;
        let mut filters = HashMap::new();
        let mut stage = stage::Stage::default();
        let mut compare = None;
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
            if let Some(id) = &opts.dev.compare {
                if let Some(film) = m.films.iter().find(|f| &f.id == id) {
                    compare = Some(Compare {
                        film_id: film.id.clone(),
                        look: film.looks[0].look.clone(),
                    });
                }
            }
        }
        if let Some(wipe) = opts.dev.wipe {
            stage.wipe = wipe.clamp(0.0, 1.0);
        }
        if let Some(s) = opts.dev.strength {
            strength = s;
        }
        if let Some(g) = opts.dev.grain.as_deref().and_then(GrainChoice::from_tag) {
            grain = g;
        }
        if let Some(v) = &opts.dev.view {
            view = if v == "contact" {
                View::Contact
            } else {
                View::Stage
            };
        }
        if let Some(b) = opts.dev.browse.as_deref().and_then(Browse::from_tag) {
            browse = b;
        }
        if let Some(h) = opts.dev.strip {
            strip_height = h;
        }
        if let Some(favs) = &opts.dev.fav {
            favorites.extend(favs.split(',').map(|s| s.trim().to_string()));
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
            stale: HashSet::new(),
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
            grain,
            strength,
            view,
            browse,
            favorites,
            compare,
            logos: logos::Logos::default(),
            prefs_path,
            prefs_last: saved,
            strip_height,
            setting_exposure: Arc::new(Mutex::new(false)),
            loaded: Arc::new(Mutex::new(None)),
            busy: Arc::new(Mutex::new(None)),
            action_error: Arc::new(Mutex::new(None)),
            installing: Arc::new(Mutex::new(false)),
            installed_this_run: Arc::new(Mutex::new(false)),
        }
    }

    /// Writes the preferences when they changed this frame.
    fn sync_prefs(&mut self) {
        let now = prefs::Prefs {
            strip_height: self.strip_height,
            view: match self.view {
                View::Stage => "stage".into(),
                View::Contact => "contact".into(),
            },
            browse: self.browse.tag().into(),
            strength: self.strength,
            grain: self.grain.tag().into(),
            favorites: {
                let mut favs: Vec<String> = self.favorites.iter().cloned().collect();
                favs.sort();
                favs
            },
        };
        if now != self.prefs_last {
            prefs::save(&self.prefs_path, &now);
            self.prefs_last = now;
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
            if !self.opts.dev.assume_ready {
                // Both of our groups must be loaded: the films, and the
                // strength presets when this version ships them.
                let mut needed = vec![manifest.group.as_str()];
                if !manifest.strength_group.is_empty() {
                    needed.push(manifest.strength_group.as_str());
                }
                if !needed
                    .iter()
                    .all(|need| groups.iter().any(|g| g == need))
                {
                    let installed_now = *self.installed_this_run.lock().unwrap();
                    let on_disk = self
                        .opts
                        .data_dir
                        .join("xmp-presets")
                        .join(&manifest.group)
                        .join(format!("{}.xmp", manifest.unload_preset))
                        .exists()
                        && hb_film::preset::Installed::read(&self.opts.data_dir)
                            .is_some_and(|i| i.assets == self.assets_fp);
                    return if installed_now || on_disk {
                        Gate::RestartNeeded
                    } else {
                        Gate::NotInstalled
                    };
                }
                // The presets are listed, but maybe an earlier version's:
                // the app keeps what it read when it started.
                let installed = hb_film::preset::Installed::read(&self.opts.data_dir);
                match installed {
                    Some(i) if i.assets == self.assets_fp => {
                        if i.app_pid.is_some()
                            && i.app_pid == hb_film::preset::app_pid(&self.opts.data_dir)
                        {
                            return Gate::RestartNeeded;
                        }
                    }
                    _ => return Gate::Outdated,
                }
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

    /// The loaded film as the app reports it (our preset last applied —
    /// a film, strength or grain preset), falling back to what this
    /// window remembers for the parts a name alone doesn't say.
    fn loaded_film(&self, manifest: &Manifest) -> Option<Loaded> {
        let poll = self.poll.lock().unwrap();
        if let Some(state) = &poll.state {
            if let Some((name, group)) = &state.preset {
                // The state names the preset without its group today; our
                // names are distinctive, so a name match is enough.
                let ours = group.is_empty()
                    || group == &manifest.group
                    || (!manifest.strength_group.is_empty()
                        && group == &manifest.strength_group);
                if ours {
                    if name == &manifest.unload_preset {
                        return None;
                    }
                    let remembered = self.loaded.lock().unwrap().clone();
                    // A strength preset: "{look} · 50%".
                    if let (base, Some(pct)) = hb_film::preset::split_strength(name) {
                        if let Some(film) = film_of_look(manifest, base) {
                            let grain = remembered
                                .filter(|l| l.look == base)
                                .map(|l| l.grain)
                                .unwrap_or(GrainChoice::G6x6);
                            return Some(Loaded {
                                film_id: film.id.clone(),
                                look: base.to_string(),
                                grain,
                                strength: pct,
                            });
                        }
                    }
                    // A grain preset: "{film name} · Grain 35mm".
                    if let (base, Some(format)) = hb_film::preset::split_grain(name) {
                        if let Some(film) = manifest.films.iter().find(|f| f.name == base) {
                            let same = remembered.filter(|l| l.film_id == film.id);
                            return Some(Loaded {
                                film_id: film.id.clone(),
                                look: same
                                    .as_ref()
                                    .map(|l| l.look.clone())
                                    .unwrap_or_else(|| film.looks[0].look.clone()),
                                grain: GrainChoice::from_tag(format)
                                    .unwrap_or(GrainChoice::G6x6),
                                strength: same.map(|l| l.strength).unwrap_or(100),
                            });
                        }
                    }
                    // The film preset itself: the look's name.
                    if let Some(film) = film_of_look(manifest, name) {
                        let same = remembered.filter(|l| l.look == *name);
                        return Some(Loaded {
                            film_id: film.id.clone(),
                            look: name.clone(),
                            grain: same
                                .as_ref()
                                .map(|l| l.grain)
                                .unwrap_or(GrainChoice::G6x6),
                            strength: same.map(|l| l.strength).unwrap_or(100),
                        });
                    }
                    // "Grain Off" (or an unknown name of ours): what the
                    // window remembers stands.
                }
            }
        }
        drop(poll);
        self.loaded.lock().unwrap().clone()
    }

    /// Loads `look` with the window's strength and grain, as one action.
    fn load_film(&self, ctx: &egui::Context, manifest: &Manifest, film: &ManifestFilm, look: &str) {
        let mut presets = vec![(look.to_string(), manifest.group.clone())];
        // The look preset is 100%; a reduced strength applies on top.
        let mut strength = 100;
        if self.strength != 100
            && !manifest.strength_group.is_empty()
            && manifest.strengths.contains(&self.strength)
        {
            strength = self.strength;
            presets.push((
                hb_film::preset::strength_preset_name(look, self.strength),
                manifest.strength_group.clone(),
            ));
        }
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
                strength,
            }),
        );
    }

    /// Sends the photo's Exposure to the app (the EI dial), guarded by
    /// the polled edit identity; the reply's state replaces the poll's.
    fn set_exposure(&self, ctx: &egui::Context, value: f64) {
        let (photo_id, generation, revision) = {
            let poll = self.poll.lock().unwrap();
            match &poll.state {
                Some(s) => match &s.photo {
                    Some((id, _)) => (*id, s.generation, s.revision),
                    None => return,
                },
                None => return,
            }
        };
        let busy = self.setting_exposure.clone();
        {
            let mut b = busy.lock().unwrap();
            if *b {
                return;
            }
            *b = true;
        }
        let ctl = self.ctl.clone();
        let poll = self.poll.clone();
        let error = self.action_error.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            match ctl.set_exposure(value, photo_id, generation, revision) {
                Ok(state) => {
                    poll.lock().unwrap().state = Some(state);
                }
                Err(Unreachable::Error(e)) if e.starts_with("stale_target") => {
                    // The edit moved under the dial (the user edited in
                    // the app); the next poll shows where it went.
                }
                Err(Unreachable::Error(e)) => {
                    *error.lock().unwrap() = Some(format!("Exposure: {e}"));
                }
                Err(_) => {}
            }
            *busy.lock().unwrap() = false;
            ctx.request_repaint();
        });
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
        let strength_group = manifest.strength_group.clone();
        let installing = self.installing.clone();
        let done = self.installed_this_run.clone();
        let error = self.action_error.clone();
        let ctx = ctx.clone();
        *installing.lock().unwrap() = true;
        std::thread::spawn(move || {
            let result = (|| -> Result<(), String> {
                // The film presets, and the strength presets as their
                // own group when this version ships them.
                let mut sets = vec![("presets", group.clone())];
                if !strength_group.is_empty() && assets.join("presets-strength").is_dir() {
                    sets.push(("presets-strength", strength_group.clone()));
                }
                for (folder, into) in sets {
                    let dst = data.join("xmp-presets").join(&into);
                    std::fs::create_dir_all(&dst).map_err(|e| e.to_string())?;
                    for entry in
                        std::fs::read_dir(assets.join(folder)).map_err(|e| e.to_string())?
                    {
                        let entry = entry.map_err(|e| e.to_string())?;
                        if entry.path().extension().and_then(|e| e.to_str()) == Some("xmp") {
                            std::fs::copy(entry.path(), dst.join(entry.file_name()))
                                .map_err(|e| e.to_string())?;
                        }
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
                hb_film::preset::Installed::record(&data, &assets).map_err(|e| e.to_string())
            })();
            match result {
                Ok(()) => *done.lock().unwrap() = true,
                Err(e) => *error.lock().unwrap() = Some(format!("Install failed: {e}")),
            }
            *installing.lock().unwrap() = false;
            ctx.request_repaint();
        });
    }

    fn renderer(&self, manifest: &Manifest) -> tiles::Renderer {
        tiles::Renderer {
            app_bin: self.opts.app_bin.clone(),
            data_dir: self.opts.data_dir.clone(),
            assets: self.opts.assets.clone(),
            group: manifest.group.clone(),
            base_look: manifest.unload_preset.clone(),
            catalog: self.ctl.catalog(),
            fingerprint: self.assets_fp.clone(),
        }
    }

    /// Starts (or restarts) the tile renders when the photo or its edit
    /// changed.
    fn sync_tiles(&mut self, ctx: &egui::Context, manifest: &Manifest) {
        let source = {
            let poll = self.poll.lock().unwrap();
            match &poll.state {
                // The renderer reads the edit from the catalog, so an edit
                // still being saved waits for the next poll.
                Some(s) if !s.saving => match &s.photo {
                    Some((_, p)) => tiles::Source {
                        photo: p.clone(),
                        edit: s.edit_key.clone(),
                    },
                    None => return,
                },
                _ => return,
            }
        };
        let same_photo = {
            let t = self.tiles.lock().unwrap();
            if t.source.as_ref() == Some(&source) {
                return;
            }
            t.source.as_ref().is_some_and(|s| s.photo == source.photo)
        };
        self.queued.clear();
        self.large_wanted_at = None;
        if same_photo {
            // An edit: the old frames stay up until the new ones land.
            self.stale = self.textures.keys().cloned().collect();
        } else {
            self.clear_frames();
        }
        let mut looks: Vec<String> = manifest
            .films
            .iter()
            .flat_map(|f| f.looks.iter().map(|l| l.look.clone()))
            .collect();
        looks.push(manifest.unload_preset.clone());
        tiles::spawn(
            self.tiles.clone(),
            ctx.clone(),
            self.renderer(manifest),
            looks,
            source,
            560,
        );
    }

    /// A new photo: nothing shown so far applies to it. The wipe divider
    /// stays where the user put it — only the crossfade state belongs to
    /// the old photo.
    fn clear_frames(&mut self) {
        self.textures.clear();
        self.stale.clear();
        self.large_order.clear();
        self.base_luma = None;
        self.stage = self.stage.for_new_photo();
        self.hover_stops = None;
    }

    /// Whether `key` still needs its tile decoded.
    fn wants_decode(&self, key: &str) -> bool {
        (!self.textures.contains_key(key) || self.stale.contains(key)) && !self.queued.contains(key)
    }

    /// The sharp renders the stage wants right now: the selected film as
    /// set up (strength and grain included), the pinned compare side,
    /// and the base rendering for the wipe.
    fn large_specs(&self, manifest: &Manifest) -> Vec<tiles::LargeSpec> {
        let film = self.current_film(manifest);
        let look = self.current_look(manifest);
        let amount = self.strength as f64 / 100.0;
        let mut specs = vec![tiles::LargeSpec {
            key: spec_key(&look, self.strength, self.grain),
            look: look.clone(),
            amount,
            grain: self.grain.settings(film),
        }];
        if let Some(c) = &self.compare {
            if let Some(cfilm) = manifest.films.iter().find(|f| f.id == c.film_id) {
                let key = spec_key(&c.look, self.strength, self.grain);
                if specs.iter().all(|s| s.key != key) {
                    specs.push(tiles::LargeSpec {
                        key,
                        look: c.look.clone(),
                        amount,
                        grain: self.grain.settings(cfilm),
                    });
                }
            }
        }
        specs.push(tiles::LargeSpec {
            key: manifest.unload_preset.clone(),
            look: manifest.unload_preset.clone(),
            amount: 1.0,
            grain: hb_film::grain::OFF,
        });
        specs
    }

    /// Starts the sharp render once the selection has settled on a setup
    /// whose large tiles aren't rendered (or rendering) yet. The base
    /// rendering comes along: the stage's wipe needs both sides sharp.
    fn sync_large(&mut self, ctx: &egui::Context, manifest: &Manifest) {
        let specs = self.large_specs(manifest);
        let wanted: String = specs
            .iter()
            .map(|s| s.key.as_str())
            .collect::<Vec<_>>()
            .join("|");
        match &self.large_wanted_at {
            Some((w, _)) if *w == wanted => {}
            _ => self.large_wanted_at = Some((wanted, std::time::Instant::now())),
        }
        let elapsed = self.large_wanted_at.as_ref().unwrap().1.elapsed();
        if elapsed < LARGE_DEBOUNCE {
            ctx.request_repaint_after(LARGE_DEBOUNCE - elapsed);
            return;
        }
        let (source, missing) = {
            let t = self.tiles.lock().unwrap();
            // The sharp pass waits its turn: the 560 px set and any
            // earlier sharp render keep the renderer to themselves.
            if t.running || t.large_running {
                return;
            }
            let Some(source) = t.source.clone() else {
                return;
            };
            let missing: Vec<tiles::LargeSpec> = specs
                .into_iter()
                .filter(|s| !t.large.contains_key(&s.key))
                .collect();
            (source, missing)
        };
        if missing.is_empty() {
            return;
        }
        tiles::spawn_large(
            self.tiles.clone(),
            ctx.clone(),
            self.renderer(manifest),
            missing,
            source,
            LARGE_EDGE,
        );
    }

    /// Sends rendered tiles without textures to the decode worker: every
    /// 560 px tile (with its strip-sized copy), and the sharp tiles the
    /// stage is showing.
    fn queue_decodes(&mut self, manifest: &Manifest) {
        let specs = self.large_specs(manifest);
        let jobs: Vec<tiles::DecodeJob> = {
            let t = self.tiles.lock().unwrap();
            let mut jobs = Vec::new();
            for (look, tile) in &t.map {
                if let Tile::Ready(path) = tile {
                    if self.wants_decode(look) {
                        jobs.push(tiles::DecodeJob {
                            key: look.clone(),
                            path: path.clone(),
                            // The base tile doubles as the hover's
                            // print-value map.
                            luma: look == &manifest.unload_preset,
                            thumb: true,
                        });
                    }
                }
            }
            for spec in &specs {
                if let Some(Tile::Ready(path)) = t.large.get(&spec.key) {
                    let key = format!("large/{}", spec.key);
                    if self.wants_decode(&key) {
                        jobs.push(tiles::DecodeJob {
                            key,
                            path: path.clone(),
                            luma: false,
                            thumb: false,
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
                    thumb,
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
                    self.stale.remove(&key);
                    // The strip-sized copy rides along.
                    if let Some(thumb) = thumb {
                        let tkey = format!("thumb/{key}");
                        let handle = ctx.load_texture(&tkey, thumb, egui::TextureOptions::LINEAR);
                        self.textures.insert(tkey.clone(), handle);
                        self.stale.remove(&tkey);
                    }
                    // A fresh small frame beats the sharp ones of the
                    // previous edit (any strength or grain of this look).
                    let stale_sharp: Vec<String> = self
                        .stale
                        .iter()
                        .filter(|k| {
                            k.strip_prefix("large/")
                                .is_some_and(|spec| spec_look(spec) == key)
                        })
                        .cloned()
                        .collect();
                    for sharp in stale_sharp {
                        self.stale.remove(&sharp);
                        self.textures.remove(&sharp);
                        self.large_order.retain(|k| k != &sharp);
                    }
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
                let spec = spec_key(&self.current_look(manifest), self.strength, self.grain);
                let t = self.tiles.lock().unwrap();
                !t.running
                    && !t.large_running
                    && self.stale.is_empty()
                    && (self.view == View::Contact
                        || self.textures.contains_key(&format!("large/{spec}")))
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
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            Some(_) if !settled => self.shot_settled_at = None,
            _ => {}
        }
    }

    /// Moves the selection `dir` films along, skipping films the browse
    /// filter leaves out; stays put when nothing lies that way.
    fn step_selection(&mut self, manifest: &Manifest, dir: i32) {
        let mut ix = self.selected as i32;
        loop {
            ix += dir;
            if ix < 0 || ix >= manifest.films.len() as i32 {
                return;
            }
            if self
                .browse
                .admits(&manifest.films[ix as usize], &self.favorites)
            {
                self.selected = ix as usize;
                self.scroll_to_selected = true;
                return;
            }
        }
    }

    /// Pins (or unpins) `film` as the wipe's compare side.
    fn toggle_compare(&mut self, manifest: &Manifest) {
        let film = self.current_film(manifest);
        if self.compare.as_ref().is_some_and(|c| c.film_id == film.id) {
            self.compare = None;
        } else {
            self.compare = Some(Compare {
                film_id: film.id.clone(),
                look: self.current_look(manifest),
            });
        }
    }

    /// Left and Right change film (following the browse filter), Enter
    /// loads, G flips to the contact sheet and back, Esc leaves it,
    /// C pins the film to the wipe, F marks it a favorite — unless a
    /// control has keyboard focus, whose keys they are then.
    fn keyboard(&mut self, ctx: &egui::Context, manifest: &Manifest) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (left, right, enter, sheet, escape, pin, fav) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::G),
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::C),
                i.key_pressed(egui::Key::F),
            )
        });
        if left {
            self.step_selection(manifest, -1);
        }
        if right {
            self.step_selection(manifest, 1);
        }
        if enter && self.busy.lock().unwrap().is_none() {
            let film = self.current_film(manifest).clone();
            let look = self.current_look(manifest);
            self.load_film(ctx, manifest, &film, &look);
        }
        if sheet {
            self.view = match self.view {
                View::Stage => View::Contact,
                View::Contact => View::Stage,
            };
        }
        if escape && self.view == View::Contact {
            self.view = View::Stage;
        }
        if pin {
            self.toggle_compare(manifest);
        }
        if fav {
            let id = self.current_film(manifest).id.clone();
            if !self.favorites.remove(&id) {
                self.favorites.insert(id);
            }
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
    /// the ones the stage is showing (film, compare side, base).
    fn evict_large(&mut self, manifest: &Manifest) {
        let keep: Vec<String> = self
            .large_specs(manifest)
            .into_iter()
            .map(|s| format!("large/{}", s.key))
            .collect();
        while self.large_order.len() > LARGE_TEXTURES {
            let Some(pos) = self.large_order.iter().position(|k| !keep.contains(k)) else {
                break;
            };
            let key = self.large_order.remove(pos);
            self.textures.remove(&key);
            self.stale.remove(&key);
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

        let win = root.max_rect();
        let ready = gate == Gate::Ready;
        egui::Panel::top("header")
            .exact_size(38.0)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(tone::gray(26)))
            .show(root, |ui| self.header(ui, &manifest, ready));
        egui::Panel::bottom("status")
            .exact_size(24.0)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(tone::gray(26)))
            .show(root, |ui| self.status_strip(ui, &gate));

        if gate == Gate::Ready {
            self.keyboard(&ctx, &manifest);
            let loaded = self.loaded_film(&manifest);
            // The strip: its top edge drags, and until someone drags it
            // the height follows the window.
            let default_h = if self.strip_height > 0.0 {
                self.strip_height.clamp(filmstrip::MIN_HEIGHT, filmstrip::MAX_HEIGHT)
            } else {
                (win.height() * 0.18).clamp(118.0, 180.0)
            };
            let strip = egui::Panel::bottom("filmstrip")
                .resizable(true)
                .default_size(default_h)
                .size_range(Rangef::new(filmstrip::MIN_HEIGHT, filmstrip::MAX_HEIGHT))
                .show_separator_line(false)
                .frame(egui::Frame::NONE.fill(tone::gray(15)))
                .show(root, |ui| {
                    self.filmstrip_ui(ui, &manifest, loaded.as_ref());
                    let rect = ui.max_rect();
                    ui.painter().hline(
                        rect.x_range(),
                        rect.top(),
                        Stroke::new(1.0, tone::gray(32)),
                    );
                });
            let shown = strip.response.rect.height();
            if (shown - default_h).abs() > 1.0 {
                self.strip_height = shown;
            }
            let inspector_w = (win.width() * 0.26).clamp(280.0, 380.0);
            egui::Panel::right("inspector")
                .exact_size(inspector_w)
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
                                    self.inspector_ui(
                                        ui,
                                        &ctx,
                                        &manifest,
                                        loaded.as_ref(),
                                        inspector_w,
                                    )
                                });
                        });
                    let rect = ui.max_rect();
                    ui.painter().vline(
                        rect.left(),
                        rect.y_range(),
                        Stroke::new(1.0, tone::gray(15)),
                    );
                });
            egui::CentralPanel::no_frame()
                .frame(egui::Frame::NONE.fill(tone::gray(15)))
                .show(root, |ui| match self.view {
                    View::Stage => self.stage_ui(ui, &manifest),
                    View::Contact => self.contact_ui(ui, &manifest, loaded.as_ref()),
                });
            // Every panel had its chance to bring the selection into view.
            self.scroll_to_selected = false;
        } else {
            egui::CentralPanel::no_frame()
                .frame(egui::Frame::NONE.fill(tone::gray(15)))
                .show(root, |ui| self.gate_card(ui, &ctx, &manifest, &gate));
        }
        self.sync_prefs();
        self.dev_shot(&ctx, &manifest, &gate);
    }
}

impl FilmWindow {
    fn header(&mut self, ui: &mut egui::Ui, manifest: &Manifest, ready: bool) {
        ui.horizontal_centered(|ui| {
            ui.add_space(16.0);
            // Hasselblad's mark, then the window's name.
            if let Some((id, size)) = self.logos.mark(ui.ctx(), logos::Maker::Hasselblad, 9.0) {
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                ui.painter().image(
                    id,
                    rect,
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
                    tone::gray(225),
                );
                ui.add_space(2.0);
            }
            ui.label(
                egui::RichText::new("FILM MAGAZINE")
                    .size(text::LABEL)
                    .strong()
                    .color(tone::gray(236)),
            );
            ui.label(
                egui::RichText::new(format!("· {} simulated films", manifest.films.len()))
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
                drop(poll);
                if ready {
                    ui.add_space(12.0);
                    // The view, as a two-way switch (G flips it too).
                    let sheet = self.view == View::Contact;
                    if header_chip(ui, "SHEET", sheet) && !sheet {
                        self.view = View::Contact;
                    }
                    if header_chip(ui, "STAGE", !sheet) && sheet {
                        self.view = View::Stage;
                    }
                    ui.label(
                        egui::RichText::new("VIEW")
                            .size(text::MICRO)
                            .color(tone::gray(125)),
                    );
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
                Gate::Outdated => (tone::WARNING, "Films need an update"),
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
            Gate::NotInstalled => {
                let looks = manifest.films.iter().map(|f| f.looks.len()).sum::<usize>();
                let presets = manifest.films.len() * 3 + 2;
                let strengths = looks * manifest.strengths.len();
                let groups = if manifest.strength_group.is_empty() {
                    format!("group “{}”", manifest.group)
                } else {
                    format!(
                        "groups “{}” and “{}”",
                        manifest.group, manifest.strength_group
                    )
                };
                (
                    "The films aren't installed yet",
                    format!(
                        "Install copies {} looks and {} presets into your RAWmakase library \
                         ({groups}). Nothing changes any photo.",
                        looks + 1,
                        presets + strengths,
                    ),
                    if installing {
                        None
                    } else {
                        Some("Install films")
                    },
                )
            }
            Gate::Outdated => (
                "The films have an update",
                "Your RAWmakase library holds an earlier version of these films. Updating \
                 replaces the looks and presets — this version adds the strength presets \
                 (25, 50 and 75%). Photos that already use a film keep their look until \
                 you load it again."
                    .into(),
                if installing {
                    None
                } else {
                    Some("Update films")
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

/// A small view-switch chip for the header.
fn header_chip(ui: &mut egui::Ui, title: &str, on: bool) -> bool {
    let width = 14.0 + title.len() as f32 * 6.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 20.0), Sense::click());
    let fill = if on {
        tone::gray(59)
    } else if response.hovered() {
        tone::gray(43)
    } else {
        tone::gray(33)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 4.0, fill);
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        title,
        egui::FontId::proportional(text::MICRO),
        if on { tone::gray(236) } else { tone::gray(160) },
    );
    response.clicked()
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
