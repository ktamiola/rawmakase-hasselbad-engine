//! The Film Magazine window: browse the films on your own photo, read
//! their properties, load one into RAWmakase.
//!
//! Drawn in RAWmakase's own greys, spacing and type sizes so it reads as
//! part of the app; the one invented detail is the film-back status slot,
//! white when a film is loaded and signal-red when none is, like the
//! reminder slot on a Hasselblad magazine. Film tiles are the open photo
//! at default development plus the film preset, rendered by the app's own
//! headless renderer and cached.

use crate::appctl::{AppState, Control, Unreachable};
use crate::tiles::{self, Tile, Tiles};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2,
};
use hb_film::manifest::Manifest;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

// ---- RAWmakase's design tokens (values from its `ui/design.rs`). ----
mod tone {
    use eframe::egui::Color32;
    pub fn gray(v: u8) -> Color32 {
        Color32::from_gray(v)
    }
    pub const ACCENT: Color32 = Color32::from_rgb(62, 88, 115);
    pub const ACCENT_HOVER: Color32 = Color32::from_rgb(74, 104, 136);
    pub const DANGER: Color32 = Color32::from_rgb(214, 120, 110);
    pub const WARNING: Color32 = Color32::from_rgb(222, 184, 92);
    // The film-back slot's two states.
    pub const SLOT_LOADED: Color32 = Color32::from_gray(236);
    pub const SLOT_EMPTY: Color32 = Color32::from_rgb(96, 30, 26);
    pub const SLOT_EMPTY_TEXT: Color32 = Color32::from_rgb(228, 142, 132);
}
mod text {
    pub const MICRO: f32 = 10.0;
    pub const SMALL: f32 = 11.0;
    pub const LABEL: f32 = 12.0;
    pub const BODY: f32 = 13.0;
    pub const TITLE: f32 = 16.0;
}

pub struct Options {
    pub assets: PathBuf,
    pub app_bin: PathBuf,
    pub data_dir: PathBuf,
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
            .with_inner_size([780.0, 600.0])
            .with_min_inner_size([680.0, 520.0]),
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
    textures: HashMap<String, egui::TextureHandle>,
    selected: usize,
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
        Self {
            manifest,
            assets_fp,
            ctl,
            opts,
            poll,
            tiles: Arc::new(Mutex::new(Tiles::default())),
            textures: HashMap::new(),
            selected: 0,
            filters: HashMap::new(),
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
        self.textures.clear();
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

    /// Uploads a few freshly rendered tiles per frame.
    fn upload_textures(&mut self, ctx: &egui::Context) {
        let ready: Vec<(String, PathBuf)> = {
            let t = self.tiles.lock().unwrap();
            t.map
                .iter()
                .filter_map(|(look, tile)| match tile {
                    Tile::Ready(path) if !self.textures.contains_key(look) => {
                        Some((look.clone(), path.clone()))
                    }
                    _ => None,
                })
                .take(4)
                .collect()
        };
        for (look, path) in ready {
            if let Ok(img) = image::open(&path) {
                let rgba = img.to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                let handle = ctx.load_texture(&look, color, egui::TextureOptions::LINEAR);
                self.textures.insert(look, handle);
            } else {
                self.tiles.lock().unwrap().map.insert(look, Tile::Failed);
            }
        }
    }
}

fn apply_theme(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = tone::gray(22);
    v.window_fill = tone::gray(22);
    v.extreme_bg_color = tone::gray(15);
    v.faint_bg_color = tone::gray(26);
    v.widgets.noninteractive.bg_fill = tone::gray(22);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, tone::gray(200));
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, tone::gray(52));
    v.widgets.inactive.bg_fill = tone::gray(43);
    v.widgets.inactive.weak_bg_fill = tone::gray(43);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, tone::gray(200));
    v.widgets.hovered.bg_fill = tone::gray(59);
    v.widgets.hovered.weak_bg_fill = tone::gray(59);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, tone::gray(236));
    v.widgets.active.bg_fill = tone::gray(67);
    v.widgets.active.weak_bg_fill = tone::gray(67);
    v.selection.bg_fill = tone::ACCENT;
    v.selection.stroke = Stroke::new(1.0, tone::gray(250));
    v.hyperlink_color = Color32::from_rgb(135, 160, 176);
    ctx.set_visuals(v);
}

fn spawn_poll(ctl: Arc<Control>, poll: Arc<Mutex<Poll>>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let mut tick = 0u64;
        loop {
            let state = ctl.state();
            let groups = if tick % 4 == 0 {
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
                    .frame(egui::Frame::NONE.fill(tone::gray(22)))
                    .show(root, |ui| {
                        state_card(ui, "Film assets missing", &e, None);
                    });
                return;
            }
        };
        let gate = self.gate(&manifest);
        if gate == Gate::Ready {
            self.sync_tiles(&ctx, &manifest);
            self.upload_textures(&ctx);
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

        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(tone::gray(22)))
            .show(root, |ui| {
                match &gate {
                    Gate::Ready => {
                        let loaded = self.loaded_film(&manifest);
                        ui.horizontal_top(|ui| {
                            let list_width = 264.0;
                            ui.allocate_ui_with_layout(
                                Vec2::new(list_width, ui.available_height()),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| self.film_list(ui, &manifest, loaded.as_ref()),
                            );
                            ui.add(egui::Separator::default().vertical().spacing(0.0));
                            let pane = ui.available_width();
                            egui::ScrollArea::vertical()
                                .id_salt("detail")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    // The scroll content inherits the row's
                                    // left-to-right layout; the detail is a
                                    // column of the pane's width, capped so
                                    // spec rows stay readable when wide.
                                    ui.vertical(|ui| {
                                        ui.set_width(pane.min(620.0));
                                        egui::Frame::NONE
                                            .inner_margin(egui::Margin::symmetric(16, 12))
                                            .show(ui, |ui| {
                                                self.detail(ui, &ctx, &manifest, loaded.as_ref())
                                            });
                                    });
                                });
                        });
                    }
                    gate => self.gate_card(ui, &ctx, &manifest, gate),
                }
            });
    }
}

impl FilmWindow {
    fn header(&self, ui: &mut egui::Ui, _manifest: &Manifest) {
        ui.horizontal_centered(|ui| {
            ui.add_space(16.0);
            ui.label(
                egui::RichText::new("FILM MAGAZINE")
                    .size(text::LABEL)
                    .strong()
                    .color(tone::gray(236)),
            );
            ui.label(
                egui::RichText::new("· Hasselblad Engine · simulated films")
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
                Gate::Ready => (Color32::from_rgb(120, 180, 130), "Connected"),
                Gate::Checking => (tone::gray(125), "Checking…"),
                Gate::NoPhoto => (tone::WARNING, "No photo open"),
                Gate::RestartNeeded => (tone::WARNING, "Restart needed"),
                Gate::NotInstalled => (tone::WARNING, "Films not installed"),
                _ => (tone::DANGER, "Not connected"),
            };
            let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
            ui.painter()
                .circle_filled(dot.center() - Vec2::new(0.0, 0.0), 3.0, color);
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

    fn film_list(&mut self, ui: &mut egui::Ui, manifest: &Manifest, loaded: Option<&Loaded>) {
        egui::ScrollArea::vertical()
            .id_salt("films")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(8.0);
                let mut last_kind = "";
                for i in 0..manifest.films.len() {
                    let film = &manifest.films[i];
                    if film.kind != last_kind {
                        last_kind = &film.kind;
                        ui.add_space(if i == 0 { 0.0 } else { 10.0 });
                        ui.horizontal(|ui| {
                            ui.add_space(16.0);
                            ui.label(
                                egui::RichText::new(film.kind_title().to_uppercase())
                                    .size(text::MICRO)
                                    .color(tone::gray(125)),
                            );
                        });
                        ui.add_space(2.0);
                    }
                    self.film_row(ui, manifest, i, loaded);
                }
                ui.add_space(8.0);
            });
    }

    fn film_row(
        &mut self,
        ui: &mut egui::Ui,
        manifest: &Manifest,
        index: usize,
        loaded: Option<&Loaded>,
    ) {
        let film = &manifest.films[index];
        let selected = index == self.selected;
        let is_loaded = loaded.is_some_and(|l| l.film_id == film.id);
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 46.0), Sense::click());
        if response.clicked() {
            self.selected = index;
        }
        let bg = if selected {
            tone::gray(43)
        } else if response.hovered() {
            tone::gray(32)
        } else {
            tone::gray(22)
        };
        let painter = ui.painter();
        let row = rect.shrink2(Vec2::new(8.0, 1.0));
        painter.rect_filled(row, 4.0, bg);
        if selected {
            painter.rect_stroke(
                row,
                4.0,
                Stroke::new(1.0, tone::gray(67)),
                StrokeKind::Inside,
            );
        }
        // The thumbnail: the film's base look on the open photo.
        let thumb = Rect::from_min_size(row.min + Vec2::new(6.0, 5.0), Vec2::splat(36.0));
        let look = &film.looks[0].look;
        match self.textures.get(look) {
            Some(tex) => {
                let size = tex.size_vec2();
                // Center-crop square.
                let (uw, uh) = if size.x > size.y {
                    let m = (1.0 - size.y / size.x) / 2.0;
                    ((m, 0.0), (1.0 - m, 1.0))
                } else {
                    let m = (1.0 - size.x / size.y) / 2.0;
                    ((0.0, m), (1.0, 1.0 - m))
                };
                painter.image(
                    tex.id(),
                    thumb,
                    Rect::from_min_max(Pos2::new(uw.0, uw.1), Pos2::new(uh.0, uh.1)),
                    Color32::WHITE,
                );
            }
            None => {
                painter.rect_filled(thumb, 2.0, tone::gray(32));
                painter.text(
                    thumb.center(),
                    Align2::CENTER_CENTER,
                    "·",
                    FontId::proportional(text::LABEL),
                    tone::gray(110),
                );
            }
        }
        painter.rect_stroke(
            thumb,
            2.0,
            Stroke::new(1.0, tone::gray(15)),
            StrokeKind::Inside,
        );
        // Name and facts.
        let name_color = if selected {
            tone::gray(236)
        } else {
            tone::gray(225)
        };
        painter.text(
            Pos2::new(thumb.right() + 10.0, row.top() + 14.0),
            Align2::LEFT_CENTER,
            &film.name,
            FontId::proportional(text::LABEL),
            name_color,
        );
        painter.text(
            Pos2::new(thumb.right() + 10.0, row.top() + 31.0),
            Align2::LEFT_CENTER,
            format!("ISO {} · {}", film.iso, film.maker),
            FontId::proportional(text::MICRO),
            tone::gray(140),
        );
        // Markers at the right edge.
        let mut right = row.right() - 8.0;
        if is_loaded {
            let dot = Pos2::new(right - 3.0, row.center().y);
            painter.circle_filled(dot, 3.0, tone::gray(236));
            right -= 14.0;
        }
        if film.discontinued() {
            painter.text(
                Pos2::new(right, row.center().y),
                Align2::RIGHT_CENTER,
                "DISC.",
                FontId::proportional(text::MICRO),
                tone::WARNING.gamma_multiply(0.8),
            );
        }
    }

    fn detail(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        manifest: &Manifest,
        loaded: Option<&Loaded>,
    ) {
        let film = manifest.films[self.selected].clone();
        let filter_ix = (*self.filters.get(&film.id).unwrap_or(&0)).min(film.looks.len() - 1);
        let look = film.looks[filter_ix].look.clone();

        // --- The photo in this film. ---
        let avail = ui.available_width();
        match self.textures.get(&look) {
            Some(tex) => {
                let size = tex.size_vec2();
                let scale = (avail / size.x).min(300.0 / size.y);
                let img_size = size * scale;
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(avail, img_size.y), Sense::hover());
                let img_rect = Rect::from_center_size(rect.center(), img_size);
                ui.painter().image(
                    tex.id(),
                    img_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
                ui.painter().rect_stroke(
                    img_rect,
                    2.0,
                    Stroke::new(1.0, tone::gray(15)),
                    StrokeKind::Outside,
                );
            }
            None => {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(avail, 220.0), Sense::hover());
                ui.painter().rect_filled(rect, 4.0, tone::gray(20));
                let rendering = self.tiles.lock().unwrap().running;
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    if rendering { "Rendering…" } else { "No tile" },
                    FontId::proportional(text::SMALL),
                    tone::gray(125),
                );
            }
        }
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new("Your photo at default development, plus this film.")
                .size(text::MICRO)
                .color(tone::gray(125)),
        );
        ui.add_space(10.0);

        // --- The film back slot and the actions. ---
        ui.horizontal(|ui| {
            film_back_slot(ui, loaded.map(|l| (l.look.as_str(), l.grain)));
            ui.add_space(8.0);
            let busy = self.busy.lock().unwrap().is_some();
            ui.vertical(|ui| {
                ui.add_space(2.0);
                let load_label = if loaded.is_some_and(|l| l.look == look) {
                    "Reload film"
                } else {
                    "Load film"
                };
                let load = ui.add_enabled(
                    !busy,
                    egui::Button::new(
                        egui::RichText::new(load_label)
                            .size(text::BODY)
                            .color(tone::gray(250)),
                    )
                    .fill(tone::ACCENT)
                    .min_size(Vec2::new(120.0, 26.0)),
                );
                if load.hovered() {
                    ui.painter().rect_stroke(
                        load.rect,
                        4.0,
                        Stroke::new(1.0, tone::ACCENT_HOVER),
                        StrokeKind::Inside,
                    );
                }
                if load.clicked() {
                    let mut presets = vec![(look.clone(), manifest.group.clone())];
                    match self.grain {
                        GrainChoice::G6x6 => {}
                        GrainChoice::G35 => presets.push((
                            format!("{} · Grain 35mm", film.name),
                            manifest.group.clone(),
                        )),
                        GrainChoice::Off => {
                            presets.push(("Grain Off".into(), manifest.group.clone()))
                        }
                    }
                    self.apply(
                        ctx,
                        presets,
                        Some(Loaded {
                            film_id: film.id.clone(),
                            look: look.clone(),
                            grain: self.grain,
                        }),
                    );
                }
                let unload = ui.add_enabled(
                    !busy && loaded.is_some(),
                    egui::Button::new(egui::RichText::new("Unload").size(text::SMALL))
                        .min_size(Vec2::new(120.0, 22.0)),
                );
                if unload.clicked() {
                    self.apply(
                        ctx,
                        vec![(manifest.unload_preset.clone(), manifest.group.clone())],
                        None,
                    );
                }
            });
        });
        ui.add_space(10.0);

        // --- Filter and grain. ---
        if film.looks.len() > 1 {
            ui.horizontal(|ui| {
                spec_label(ui, "FILTER");
                for (i, entry) in film.looks.iter().enumerate() {
                    let on = i == filter_ix;
                    if segment(ui, &entry.filter, on) && !on {
                        self.filters.insert(film.id.clone(), i);
                    }
                }
            });
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            spec_label(ui, "GRAIN");
            for choice in GrainChoice::ALL {
                let on = self.grain == choice;
                if segment(ui, choice.title(), on) && !on {
                    self.grain = choice;
                    // A loaded film follows the grain switch at once.
                    if let Some(l) = loaded {
                        if l.film_id == film.id {
                            let preset = match choice {
                                GrainChoice::G6x6 => format!("{} · Grain 6x6", film.name),
                                GrainChoice::G35 => format!("{} · Grain 35mm", film.name),
                                GrainChoice::Off => "Grain Off".into(),
                            };
                            self.apply(
                                ctx,
                                vec![(preset, manifest.group.clone())],
                                Some(Loaded {
                                    film_id: l.film_id.clone(),
                                    look: l.look.clone(),
                                    grain: choice,
                                }),
                            );
                        }
                    }
                }
            }
            let g = match self.grain {
                GrainChoice::Off => None,
                GrainChoice::G6x6 => Some(&film.grain.g6x6),
                GrainChoice::G35 => Some(&film.grain.g35),
            };
            if let Some(g) = g {
                ui.label(
                    egui::RichText::new(format!("Amount {} · Size {}", g.amount, g.size))
                        .size(text::MICRO)
                        .color(tone::gray(125)),
                );
            }
        });
        ui.add_space(12.0);

        // --- The specification rows. ---
        let not_published = "not published".to_string();
        let rows: Vec<(&str, String, bool)> = vec![
            ("ISO", film.iso.to_string(), false),
            ("PROCESS", film.process.clone(), false),
            ("INTRODUCED", film.introduced.to_string(), false),
            ("GRAIN", film.grain_label.clone(), film.grain_approximate),
            (
                "RESOLVING POWER",
                if film.resolving_power.is_empty() {
                    not_published
                } else {
                    film.resolving_power.clone()
                },
                false,
            ),
            ("AVAILABILITY", film.availability.clone(), false),
        ];
        for (label, value, approx) in rows {
            spec_row(ui, label, &value, approx);
        }
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(&film.character)
                .size(text::SMALL)
                .color(tone::gray(170)),
        );
        ui.add_space(12.0);

        // --- The tone response. ---
        spec_label_line(
            ui,
            "TONE RESPONSE — SCENE STOPS TO PRINT (GREY: WITHOUT FILM)",
        );
        tone_curve(ui, &film.tone, &manifest.base_tone);
        ui.add_space(10.0);

        // --- Source and credit. ---
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new("Source:")
                    .size(text::MICRO)
                    .color(tone::gray(125)),
            );
            ui.hyperlink_to(
                egui::RichText::new(&film.source).size(text::MICRO),
                &film.source_url,
            );
        });
        let credit = if film.color_credit {
            "Color from spektrafilm profiles by Andrea Volpato (CC BY-SA 4.0). A datasheet-driven simulation, not measured film."
        } else {
            "Modelled from the datasheet by hb-film. A simulation, not measured film."
        };
        ui.label(
            egui::RichText::new(credit)
                .size(text::MICRO)
                .color(tone::gray(110)),
        );
        ui.add_space(8.0);
    }
}

/// The film-back reminder slot: white with the film's name when loaded,
/// signal red when empty.
fn film_back_slot(ui: &mut egui::Ui, loaded: Option<(&str, GrainChoice)>) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(176.0, 52.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 3.0, tone::gray(15));
    let slot = rect.shrink(4.0);
    match loaded {
        Some((look, grain)) => {
            painter.rect_filled(slot, 2.0, tone::SLOT_LOADED);
            painter.text(
                Pos2::new(slot.left() + 8.0, slot.top() + 14.0),
                Align2::LEFT_CENTER,
                look,
                FontId::proportional(text::LABEL),
                Color32::from_gray(20),
            );
            painter.text(
                Pos2::new(slot.left() + 8.0, slot.bottom() - 11.0),
                Align2::LEFT_CENTER,
                format!("LOADED · GRAIN {}", grain.title().to_uppercase()),
                FontId::proportional(text::MICRO),
                Color32::from_gray(90),
            );
        }
        None => {
            painter.rect_filled(slot, 2.0, tone::SLOT_EMPTY);
            painter.text(
                slot.center(),
                Align2::CENTER_CENTER,
                "NO FILM",
                FontId::proportional(text::LABEL),
                tone::SLOT_EMPTY_TEXT,
            );
        }
    }
    painter.rect_stroke(
        slot,
        2.0,
        Stroke::new(1.0, tone::gray(52)),
        StrokeKind::Inside,
    );
}

fn spec_label(ui: &mut egui::Ui, label: &str) {
    ui.add_sized(
        Vec2::new(64.0, 20.0),
        egui::Label::new(
            egui::RichText::new(label)
                .size(text::MICRO)
                .color(tone::gray(125)),
        ),
    );
}

fn spec_label_line(ui: &mut egui::Ui, label: &str) {
    ui.label(
        egui::RichText::new(label)
            .size(text::MICRO)
            .color(tone::gray(125)),
    );
    ui.add_space(2.0);
}

fn spec_row(ui: &mut egui::Ui, label: &str, value: &str, approx: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 21.0), Sense::hover());
    let painter = ui.painter();
    painter.text(
        Pos2::new(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(text::MICRO),
        tone::gray(125),
    );
    let value_color = if approx {
        tone::gray(170)
    } else {
        tone::gray(225)
    };
    let shown = if approx {
        format!("{value} *")
    } else {
        value.to_string()
    };
    painter.text(
        Pos2::new(rect.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        shown,
        FontId::proportional(text::SMALL),
        value_color,
    );
    painter.hline(
        rect.x_range(),
        rect.bottom() - 1.0,
        Stroke::new(1.0, tone::gray(32)),
    );
}

/// A small segmented-control button.
fn segment(ui: &mut egui::Ui, title: &str, on: bool) -> bool {
    let galley_width = 10.0 + title.len() as f32 * 6.2;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(galley_width.max(44.0), 20.0), Sense::click());
    let painter = ui.painter();
    let fill = if on {
        tone::ACCENT
    } else if response.hovered() {
        tone::gray(59)
    } else {
        tone::gray(43)
    };
    painter.rect_filled(rect, 4.0, fill);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(text::MICRO),
        if on { tone::gray(250) } else { tone::gray(200) },
    );
    response.clicked()
}

/// The look's tone response over scene stops, with the base rendering's
/// own response as the grey reference line: what the film changes is the
/// gap between the two.
fn tone_curve(ui: &mut egui::Ui, tone_points: &[[f64; 2]], base_points: &[[f64; 2]]) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 110.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 4.0, tone::gray(20));
    painter.rect_stroke(
        rect,
        4.0,
        Stroke::new(1.0, tone::gray(32)),
        StrokeKind::Inside,
    );
    let (lo, hi) = (-6.0f64, 2.5f64);
    let to_x = |stops: f64| rect.left() + ((stops - lo) / (hi - lo)) as f32 * rect.width();
    let to_y = |out: f64| rect.bottom() - (out as f32).clamp(0.0, 1.0) * rect.height();
    // Stop grid; mid grey marked.
    let mut s = lo.ceil();
    while s <= hi {
        let x = to_x(s);
        let is_mid = s == 0.0;
        painter.vline(
            x,
            rect.y_range(),
            Stroke::new(
                1.0,
                if is_mid {
                    tone::gray(52)
                } else {
                    tone::gray(26)
                },
            ),
        );
        if is_mid {
            painter.text(
                Pos2::new(x + 3.0, rect.top() + 8.0),
                Align2::LEFT_CENTER,
                "mid grey",
                FontId::proportional(text::MICRO),
                tone::gray(110),
            );
        }
        s += 1.0;
    }
    for q in [0.25f32, 0.5, 0.75] {
        painter.hline(
            rect.x_range(),
            rect.bottom() - q * rect.height(),
            Stroke::new(1.0, tone::gray(26)),
        );
    }
    let polyline = |points: &[[f64; 2]]| -> Vec<Pos2> {
        points
            .iter()
            .filter(|p| p[0] >= lo && p[0] <= hi)
            .map(|p| Pos2::new(to_x(p[0]), to_y(p[1])))
            .collect()
    };
    if base_points.len() >= 2 {
        painter.add(egui::Shape::line(
            polyline(base_points),
            Stroke::new(1.0, tone::gray(67)),
        ));
    }
    if tone_points.len() >= 2 {
        painter.add(egui::Shape::line(
            polyline(tone_points),
            Stroke::new(1.5, Color32::from_rgb(135, 160, 176)),
        ));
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
        .fill(tone::gray(32))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(24, 20))
        .show(ui, |ui| {
            ui.set_max_width(380.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new(title)
                        .size(text::TITLE)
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
                    ui.add_space(12.0);
                    let b = ui.add(
                        egui::Button::new(
                            egui::RichText::new(action)
                                .size(text::BODY)
                                .color(tone::gray(250)),
                        )
                        .fill(tone::ACCENT)
                        .min_size(Vec2::new(140.0, 26.0)),
                    );
                    if b.clicked() {
                        on_action();
                    }
                }
            });
        });
}
