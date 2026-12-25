//! The inspector: the selected film's page beside the stage. The box-end
//! badge up top (maker's mark, name, ISO), the film's character, the
//! film-back slot and the actions, then the controls — rate at (EI),
//! strength, contrast filter, grain — the tone response (morphing from
//! film to film, filled with the film's accent, marking the tone under
//! the stage's pointer), the datasheet facts, the source and credits.

use super::logos::Maker;
use super::theme::{self, text, tone};
use super::{badge, Compare, FilmWindow, GrainChoice, Loaded};
use eframe::egui::{
    self, Align2, Color32, FontId, Mesh, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2,
};
use hb_film::manifest::Manifest;

/// The tone curve as drawn, moving toward the selected film's curve so a
/// film change reads as one response reshaping into another.
pub(super) struct CurveMorph {
    shown: Vec<[f64; 2]>,
}

impl CurveMorph {
    pub(super) fn new() -> Self {
        Self { shown: Vec::new() }
    }

    /// Moves the drawn curve toward `target`; true while still moving
    /// (the caller keeps repainting until it settles). A target of a
    /// different shape is taken at once — there is nothing meaningful to
    /// morph between.
    fn toward(&mut self, target: &[[f64; 2]], dt: f32) -> bool {
        if self.shown.len() != target.len() {
            self.shown = target.to_vec();
            return false;
        }
        // An exponential approach: most of the way in about 120 ms.
        let k = 1.0 - (-(dt.max(0.0) as f64) / 0.045).exp();
        let mut worst = 0.0f64;
        for (s, t) in self.shown.iter_mut().zip(target) {
            s[0] += (t[0] - s[0]) * k;
            s[1] += (t[1] - s[1]) * k;
            worst = worst.max((t[0] - s[0]).abs()).max((t[1] - s[1]).abs());
        }
        if worst < 1e-3 {
            // Settled: land exactly, so the drawn curve is the film's.
            self.shown = target.to_vec();
            return false;
        }
        true
    }
}

/// The exposure indexes a photographer would set: the standard
/// third-stop series.
const EI_SERIES: [u32; 28] = [
    12, 16, 20, 25, 32, 40, 50, 64, 80, 100, 125, 160, 200, 250, 320, 400, 500, 640, 800, 1000,
    1250, 1600, 2000, 2500, 3200, 4000, 5000, 6400,
];

/// The EI a film of `iso` reads when the photo sits `stops` over box
/// exposure: +1 stop on a 400 film is "rated at 200". Snapped to the
/// standard series.
pub(super) fn ei_for(iso: u32, stops: f64) -> u32 {
    let exact = (iso as f64 * (-stops).exp2()).max(1.0);
    EI_SERIES
        .iter()
        .copied()
        .min_by(|a, b| {
            let da = ((*a as f64).ln() - exact.ln()).abs();
            let db = ((*b as f64).ln() - exact.ln()).abs();
            da.total_cmp(&db)
        })
        .unwrap_or(iso)
}

/// Third-stop snapping for the dial.
fn snap_thirds(stops: f64) -> f64 {
    (stops * 3.0).round() / 3.0
}

impl FilmWindow {
    pub(super) fn inspector_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        manifest: &Manifest,
        loaded: Option<&Loaded>,
        width: f32,
    ) {
        let film = self.current_film(manifest).clone();
        let filter_ix = (*self.filters.get(&film.id).unwrap_or(&0)).min(film.looks.len() - 1);
        let look = film.looks[filter_ix].look.clone();
        let accent = theme::accent(&film.id);
        // Pin the column: one over-wide row must not widen the scroll
        // content and shift every later frame's layout.
        let column = width - 32.0;
        ui.set_width(column);

        // --- The badge, and the film's standing. ---
        badge::badge(ui, &mut self.logos, &film, accent, column);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let favorite = self.favorites.contains(&film.id);
            if segment(
                ui,
                if favorite { "FAVORITE" } else { "FAV" },
                favorite,
                accent,
            ) {
                if favorite {
                    self.favorites.remove(&film.id);
                } else {
                    self.favorites.insert(film.id.clone());
                }
            }
            ui.label(
                egui::RichText::new(format!("{} · {}", film.maker, film.kind_title()))
                    .size(text::SMALL)
                    .color(tone::gray(140)),
            );
            if film.discontinued() {
                ui.label(
                    egui::RichText::new("DISCONTINUED")
                        .size(text::MICRO)
                        .color(tone::WARNING.gamma_multiply(0.8)),
                );
            }
        });
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(&film.character)
                .size(text::SMALL)
                .color(tone::gray(170)),
        );
        ui.add_space(10.0);

        // --- The film-back slot: red empty, white loaded. ---
        let slot_t = ctx.animate_bool_with_time(
            egui::Id::new("film-back-slot"),
            loaded.is_some(),
            0.25,
        );
        film_back_slot(
            ui,
            &mut self.logos,
            slot_t,
            loaded.map(|l| {
                let maker = manifest
                    .films
                    .iter()
                    .find(|f| f.id == l.film_id)
                    .and_then(|f| Maker::of(&f.maker));
                (l, maker)
            }),
        );
        ui.add_space(8.0);

        // --- Load and unload. ---
        let busy = self.busy.lock().unwrap().is_some();
        let same_setup = loaded.is_some_and(|l| {
            l.look == look && l.grain == self.grain && l.strength == self.strength
        });
        let load_label = if same_setup {
            "Reload film"
        } else if loaded.is_some_and(|l| l.look == look) {
            "Apply setup"
        } else {
            "Load film"
        };
        if accent_button(ui, load_label, accent, !busy) {
            self.load_film(ctx, manifest, &film, &look);
        }
        ui.add_space(4.0);
        let unload = ui.add_enabled(
            !busy && loaded.is_some(),
            egui::Button::new(egui::RichText::new("Unload").size(text::SMALL))
                .min_size(Vec2::new(ui.available_width(), 22.0)),
        );
        if unload.clicked() {
            self.apply(
                ctx,
                vec![(manifest.unload_preset.clone(), manifest.group.clone())],
                None,
            );
        }
        ui.add_space(10.0);

        // --- Rate at: the photo's exposure as an EI dial. ---
        self.ei_dial(ui, ctx, &film);
        ui.add_space(8.0);

        // --- Strength. ---
        let strengths_ready = !manifest.strength_group.is_empty();
        ui.horizontal_wrapped(|ui| {
            spec_label(ui, "STRENGTH");
            for pct in [25u32, 50, 75, 100] {
                let on = self.strength == pct;
                if segment(ui, &format!("{pct}%"), on, accent) && !on {
                    self.strength = pct;
                    // A loaded film follows the switch at once.
                    if let Some(l) = loaded.filter(|l| l.film_id == film.id && !busy) {
                        let presets = if pct == 100 {
                            // Back to the film preset itself; its grain
                            // rider is re-chosen after it.
                            let mut p =
                                vec![(l.look.clone(), manifest.group.clone())];
                            match l.grain {
                                GrainChoice::G6x6 => {}
                                GrainChoice::G35 => p.push((
                                    format!("{} · Grain 35mm", film.name),
                                    manifest.group.clone(),
                                )),
                                GrainChoice::Off => {
                                    p.push(("Grain Off".into(), manifest.group.clone()))
                                }
                            }
                            p
                        } else if strengths_ready && manifest.strengths.contains(&pct) {
                            vec![(
                                hb_film::preset::strength_preset_name(&l.look, pct),
                                manifest.strength_group.clone(),
                            )]
                        } else {
                            Vec::new()
                        };
                        if !presets.is_empty() {
                            self.apply(
                                ctx,
                                presets,
                                Some(Loaded {
                                    strength: pct,
                                    ..l.clone()
                                }),
                            );
                        }
                    }
                }
            }
        });
        if !strengths_ready {
            ui.label(
                egui::RichText::new(
                    "Strength previews only — update the installed films to load one.",
                )
                .size(text::MICRO)
                .color(tone::gray(125)),
            );
        }
        ui.add_space(4.0);

        // --- Contrast filter (B&W): the glass itself. ---
        if film.looks.len() > 1 {
            ui.horizontal_wrapped(|ui| {
                spec_label(ui, "FILTER");
                for (i, entry) in film.looks.iter().enumerate() {
                    let on = i == filter_ix;
                    if filter_disc(ui, &entry.filter, on, accent) && !on {
                        self.filters.insert(film.id.clone(), i);
                        // A loaded film re-develops through the new glass.
                        if let Some(l) = loaded.filter(|l| l.film_id == film.id && !busy) {
                            let _ = l;
                            let film = film.clone();
                            let new_look = entry.look.clone();
                            self.load_film(ctx, manifest, &film, &new_look);
                        }
                    }
                }
                ui.label(
                    egui::RichText::new(film.looks[filter_ix].filter.as_str())
                        .size(text::MICRO)
                        .color(tone::gray(140)),
                );
            });
            ui.add_space(4.0);
        }

        // --- Grain. ---
        ui.horizontal_wrapped(|ui| {
            spec_label(ui, "GRAIN");
            for choice in GrainChoice::ALL {
                let on = self.grain == choice;
                if segment(ui, choice.title(), on, accent) && !on {
                    self.grain = choice;
                    // A loaded film follows the grain switch at once.
                    if let Some(l) = loaded {
                        if l.film_id == film.id && !busy {
                            let preset = match choice {
                                GrainChoice::G6x6 => format!("{} · Grain 6x6", film.name),
                                GrainChoice::G35 => format!("{} · Grain 35mm", film.name),
                                GrainChoice::Off => "Grain Off".into(),
                            };
                            self.apply(
                                ctx,
                                vec![(preset, manifest.group.clone())],
                                Some(Loaded {
                                    grain: choice,
                                    ..l.clone()
                                }),
                            );
                        }
                    }
                }
            }
        });
        let g = match self.grain {
            GrainChoice::Off => None,
            GrainChoice::G6x6 => Some(&film.grain.g6x6),
            GrainChoice::G35 => Some(&film.grain.g35),
        };
        if let Some(g) = g {
            ui.label(
                egui::RichText::new(format!(
                    "Amount {} · Size {} · grain shows once the preview sharpens",
                    g.amount, g.size
                ))
                .size(text::MICRO)
                .color(tone::gray(125)),
            );
        }
        ui.add_space(8.0);

        // --- Compare: the wipe's other side. ---
        ui.horizontal_wrapped(|ui| {
            spec_label(ui, "COMPARE");
            match self.compare.clone() {
                Some(c) => {
                    let name = manifest
                        .films
                        .iter()
                        .find(|f| f.id == c.film_id)
                        .map(|f| f.name.clone())
                        .unwrap_or_else(|| c.film_id.clone());
                    if segment(ui, &format!("{name} ·"), true, accent) {
                        self.compare = None;
                    }
                    ui.label(
                        egui::RichText::new("wipe compares it · C unpins")
                            .size(text::MICRO)
                            .color(tone::gray(125)),
                    );
                }
                None => {
                    if segment(ui, "Pin this film", false, accent) {
                        self.compare = Some(Compare {
                            film_id: film.id.clone(),
                            look: look.clone(),
                        });
                    }
                    ui.label(
                        egui::RichText::new("C · wipe shows it instead of “without film”")
                            .size(text::MICRO)
                            .color(tone::gray(125)),
                    );
                }
            }
        });
        ui.add_space(12.0);

        // --- The tone response, morphing between films. ---
        spec_label_line(
            ui,
            "TONE RESPONSE — SCENE STOPS TO PRINT (GREY: WITHOUT FILM)",
        );
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        if self.curve.toward(&film.tone, dt) {
            ctx.request_repaint();
        }
        let shown = self.curve.shown.clone();
        tone_curve(ui, &shown, &manifest.base_tone, accent, self.hover_stops);
        ui.add_space(12.0);

        // --- The remaining specification rows. ---
        let not_published = "not published".to_string();
        let rows: Vec<(&str, String, bool)> = vec![
            ("SINCE", film.introduced.to_string(), false),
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
        ui.label(
            egui::RichText::new(
                "Maker marks identify the films simulated; the makers are not affiliated.",
            )
            .size(text::MICRO)
            .color(tone::gray(110)),
        );
        ui.add_space(8.0);
    }

    /// The EI dial: the photo's global Exposure, read and set through the
    /// app, spoken as a film speed. −/＋ step thirds, dragging the
    /// readout scrubs, a double click returns to box speed.
    fn ei_dial(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, film: &hb_film::manifest::ManifestFilm) {
        let state = self.poll.lock().unwrap().state.clone();
        let sending = *self.setting_exposure.lock().unwrap();
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 54.0), Sense::hover());
        let painter = ui.painter();
        painter.text(
            Pos2::new(rect.left(), rect.top() + 7.0),
            Align2::LEFT_CENTER,
            "RATE AT",
            FontId::proportional(text::MICRO),
            tone::gray(125),
        );
        painter.text(
            Pos2::new(rect.right(), rect.top() + 7.0),
            Align2::RIGHT_CENTER,
            "THE PHOTO'S EXPOSURE, IN THIRDS",
            FontId::proportional(text::MICRO),
            tone::gray(110),
        );
        let row = Rect::from_min_max(
            Pos2::new(rect.left(), rect.top() + 16.0),
            rect.max,
        );
        let Some(state) = state else {
            painter.rect_filled(row, 4.0, tone::gray(20));
            painter.text(
                row.center(),
                Align2::CENTER_CENTER,
                "—",
                FontId::proportional(text::SMALL),
                tone::gray(110),
            );
            return;
        };
        let stops = state.exposure;
        let on_dial = (-2.0..=2.0).contains(&stops);
        let step_w = 26.0;
        let minus = Rect::from_min_size(row.min, Vec2::new(step_w, row.height()));
        let plus = Rect::from_min_size(
            Pos2::new(row.right() - step_w, row.top()),
            Vec2::new(step_w, row.height()),
        );
        let center = Rect::from_min_max(
            Pos2::new(minus.right() + 2.0, row.top()),
            Pos2::new(plus.left() - 2.0, row.bottom()),
        );
        let interactive = !sending;
        let mut target: Option<f64> = None;

        for (r, dir, label) in [(minus, -1.0f64, "−"), (plus, 1.0, "+")] {
            let resp = ui.interact(r, ui.id().with(("ei-step", dir as i32)), Sense::click());
            let fill = if !interactive {
                tone::gray(30)
            } else if resp.hovered() {
                tone::gray(59)
            } else {
                tone::gray(43)
            };
            painter.rect_filled(r, 4.0, fill);
            painter.text(
                r.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(text::BODY),
                if interactive {
                    tone::gray(225)
                } else {
                    tone::gray(110)
                },
            );
            if resp.clicked() && interactive {
                target = Some((snap_thirds(stops) + dir / 3.0).clamp(-2.0, 2.0));
            }
        }

        // The readout: EI big, the stops beside it. Dragging scrubs.
        let resp = ui.interact(center, ui.id().with("ei-scrub"), Sense::click_and_drag());
        painter.rect_filled(center, 4.0, tone::gray(15));
        painter.rect_stroke(
            center,
            4.0,
            Stroke::new(1.0, tone::gray(52)),
            StrokeKind::Inside,
        );
        // Detents along the bottom edge: thirds, taller at full stops.
        for third in -6..=6i32 {
            let x = center.left()
                + (third as f32 + 6.0) / 12.0 * (center.width() - 10.0)
                + 5.0;
            let tall = third % 3 == 0;
            let h = if tall { 6.0 } else { 3.0 };
            painter.vline(
                x,
                (center.bottom() - 2.0 - h)..=(center.bottom() - 2.0),
                Stroke::new(1.0, tone::gray(if tall { 82 } else { 52 })),
            );
        }
        if on_dial {
            let x = center.left()
                + (stops as f32 + 6.0 / 3.0) * 3.0 / 12.0 * (center.width() - 10.0)
                + 5.0;
            painter.vline(
                x,
                (center.bottom() - 10.0)..=(center.bottom() - 2.0),
                Stroke::new(2.0, tone::gray(236)),
            );
        }
        let ei = ei_for(film.iso, stops);
        let stops_text = if stops == 0.0 {
            "BOX SPEED".to_string()
        } else {
            format!("{:+.1} STOP{}", stops, if stops.abs() > 1.0 { "S" } else { "" })
        };
        painter.text(
            Pos2::new(center.left() + 10.0, center.center().y - 2.0),
            Align2::LEFT_CENTER,
            format!("EI {ei}"),
            theme::condensed_bold(19.0),
            if sending { tone::gray(140) } else { tone::gray(240) },
        );
        painter.text(
            Pos2::new(center.right() - 10.0, center.center().y - 2.0),
            Align2::RIGHT_CENTER,
            if on_dial {
                stops_text
            } else {
                format!("{stops:+.1} — OFF THE DIAL")
            },
            FontId::proportional(text::MICRO),
            tone::gray(140),
        );
        if resp.double_clicked() && interactive {
            target = Some(0.0);
        } else if resp.dragged() && interactive {
            // A scrub: a third every 24 points, accumulated across frames.
            let id = ui.id().with("ei-acc");
            let mut acc = ui.data_mut(|d| d.get_temp::<f32>(id).unwrap_or(0.0));
            acc += resp.drag_delta().x;
            let steps = (acc / 24.0).trunc();
            if steps != 0.0 {
                acc -= steps * 24.0;
                target = Some((snap_thirds(stops) + steps as f64 / 3.0).clamp(-2.0, 2.0));
            }
            ui.data_mut(|d| d.insert_temp(id, acc));
        } else if resp.drag_stopped() {
            ui.data_mut(|d| d.insert_temp(ui.id().with("ei-acc"), 0.0f32));
        }
        if let Some(value) = target {
            if (value - stops).abs() > 1e-4 {
                self.set_exposure(ctx, value);
            }
        }
    }
}

/// The film-back reminder slot, full width: white with the film's name
/// when loaded (a slip of its maker's band at the left, like the box-end
/// slide), signal red when empty, animating between the two like the
/// slide being swapped. `t` is the loaded animation, 0 empty, 1 loaded.
fn film_back_slot(
    ui: &mut egui::Ui,
    logos: &mut super::logos::Logos,
    t: f32,
    loaded: Option<(&Loaded, Option<Maker>)>,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 52.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 3.0, tone::gray(15));
    let slot = rect.shrink(4.0);
    painter.rect_filled(slot, 2.0, theme::mix(tone::SLOT_EMPTY, tone::SLOT_LOADED, t));
    if let Some((l, maker)) = loaded {
        let ink = |c: Color32| c.gamma_multiply(t);
        // The maker's band, as the slip tucked into the slot.
        let (band, band_ink) = badge::band_colors(maker);
        let tab = Rect::from_min_max(
            slot.min,
            Pos2::new(slot.left() + 44.0, slot.bottom()),
        );
        painter.rect_filled(tab, 2.0, band.gamma_multiply(t));
        if let Some(maker) = maker {
            logos.draw(
                ui.ctx(),
                painter,
                maker,
                Pos2::new(tab.left() + 5.0, tab.center().y),
                8.0,
                band_ink.gamma_multiply(t),
            );
        }
        painter.text(
            Pos2::new(tab.right() + 8.0, slot.top() + 14.0),
            Align2::LEFT_CENTER,
            &l.look,
            theme::condensed_bold(text::BODY),
            ink(Color32::from_gray(20)),
        );
        let mut line = format!("LOADED · GRAIN {}", l.grain.title().to_uppercase());
        if l.strength != 100 {
            line += &format!(" · {}%", l.strength);
        }
        painter.text(
            Pos2::new(tab.right() + 8.0, slot.bottom() - 11.0),
            Align2::LEFT_CENTER,
            line,
            FontId::proportional(text::MICRO),
            ink(Color32::from_gray(90)),
        );
    } else {
        painter.text(
            slot.center(),
            Align2::CENTER_CENTER,
            "NO FILM",
            FontId::proportional(text::LABEL),
            tone::SLOT_EMPTY_TEXT.gamma_multiply(1.0 - t),
        );
    }
    painter.rect_stroke(
        slot,
        2.0,
        Stroke::new(1.0, tone::gray(52)),
        StrokeKind::Inside,
    );
}

/// A full-width button in the film's accent, its label centered.
fn accent_button(ui: &mut egui::Ui, label: &str, accent: Color32, enabled: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), 30.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let painter = ui.painter();
    let fill = if !enabled {
        tone::gray(43)
    } else if response.hovered() {
        theme::mix(accent, Color32::WHITE, 0.08)
    } else {
        accent
    };
    painter.rect_filled(rect, 4.0, fill);
    if response.hovered() && enabled {
        painter.rect_stroke(
            rect,
            4.0,
            Stroke::new(1.0, tone::gray(250).gamma_multiply(0.6)),
            StrokeKind::Inside,
        );
    }
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(text::BODY),
        if enabled {
            tone::gray(250)
        } else {
            tone::gray(140)
        },
    );
    enabled && response.clicked()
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
    // A value that would collide with its label gets its own wrapped
    // lines under it; the narrow pane carries some long availability
    // notes.
    let label_width = 110.0;
    let galley = ui.painter().layout_no_wrap(
        shown.clone(),
        FontId::proportional(text::SMALL),
        value_color,
    );
    if galley.size().x > ui.available_width() - label_width {
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 16.0), Sense::hover());
        ui.painter().text(
            Pos2::new(rect.left(), rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(text::MICRO),
            tone::gray(125),
        );
        ui.label(
            egui::RichText::new(shown)
                .size(text::SMALL)
                .color(value_color),
        );
        ui.add_space(3.0);
        let line = ui.available_rect_before_wrap();
        ui.painter().hline(
            line.x_range(),
            line.top(),
            Stroke::new(1.0, tone::gray(32)),
        );
        ui.add_space(4.0);
        return;
    }
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 21.0), Sense::hover());
    let painter = ui.painter();
    painter.text(
        Pos2::new(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(text::MICRO),
        tone::gray(125),
    );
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

/// A small segmented-control button; the on state carries the film's
/// accent.
fn segment(ui: &mut egui::Ui, title: &str, on: bool, accent: Color32) -> bool {
    let galley_width = 10.0 + title.len() as f32 * 6.2;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(galley_width.max(44.0), 20.0), Sense::click());
    let painter = ui.painter();
    let fill = if on {
        accent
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

/// The contrast filter as the glass itself: a disc in the filter's
/// color, ringed when chosen. "None" is clear glass.
fn filter_disc(ui: &mut egui::Ui, filter: &str, on: bool, accent: Color32) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
    let painter = ui.painter();
    let center = rect.center();
    let r = 8.0;
    let glass = match filter.split_whitespace().next().unwrap_or(filter) {
        "Yellow" => Color32::from_rgb(227, 192, 42),
        "Orange" => Color32::from_rgb(222, 123, 38),
        "Red" => Color32::from_rgb(198, 56, 40),
        // Clear glass: the surround, faintly lit.
        _ => tone::gray(70),
    };
    // A hint of depth: the glass darker toward the rim.
    painter.circle_filled(center, r, glass.gamma_multiply(0.9));
    painter.circle_filled(
        Pos2::new(center.x - 2.0, center.y - 2.0),
        r * 0.45,
        Color32::WHITE.gamma_multiply(0.18),
    );
    painter.circle_stroke(
        center,
        r,
        Stroke::new(1.0, Color32::from_black_alpha(140)),
    );
    if on {
        painter.circle_stroke(center, r + 2.5, Stroke::new(1.5, accent));
    } else if response.hovered() {
        painter.circle_stroke(center, r + 2.5, Stroke::new(1.0, tone::gray(120)));
    }
    response
        .on_hover_text(if filter == "None" { "No filter" } else { filter })
        .clicked()
}

/// The print value on a polyline at `x`, by linear interpolation.
fn y_at(points: &[[f64; 2]], x: f64) -> Option<f64> {
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if x >= a[0] && x <= b[0] {
            if b[0] <= a[0] {
                return Some(a[1]);
            }
            let t = (x - a[0]) / (b[0] - a[0]);
            return Some(a[1] + t * (b[1] - a[1]));
        }
    }
    None
}

/// The look's tone response over scene stops, filled with the film's
/// accent, with the base rendering's own response as the grey reference
/// line: what the film changes is the gap between the two. `hover_stops`
/// marks the tone under the stage's pointer on both curves.
fn tone_curve(
    ui: &mut egui::Ui,
    tone_points: &[[f64; 2]],
    base_points: &[[f64; 2]],
    accent: Color32,
    hover_stops: Option<f32>,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 150.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 4.0, tone::gray(20));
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
    // The accent fill under the film's curve.
    let film_line = polyline(tone_points);
    if film_line.len() >= 2 {
        let mut mesh = Mesh::default();
        let top = accent.gamma_multiply(0.26);
        let bottom = accent.gamma_multiply(0.02);
        for p in &film_line {
            mesh.colored_vertex(*p, top);
            mesh.colored_vertex(Pos2::new(p.x, rect.bottom()), bottom);
        }
        for i in 0..film_line.len() - 1 {
            let a = (2 * i) as u32;
            mesh.add_triangle(a, a + 1, a + 2);
            mesh.add_triangle(a + 1, a + 3, a + 2);
        }
        painter.add(Shape::mesh(mesh));
    }
    if base_points.len() >= 2 {
        painter.add(egui::Shape::line(
            polyline(base_points),
            Stroke::new(1.0, tone::gray(82)),
        ));
    }
    if film_line.len() >= 2 {
        painter.add(egui::Shape::line(
            film_line,
            Stroke::new(1.8, accent.gamma_multiply(1.0).to_opaque()),
        ));
    }
    // The tone under the stage's pointer.
    if let Some(stops) = hover_stops {
        let stops = stops as f64;
        if (lo..=hi).contains(&stops) {
            let x = to_x(stops);
            painter.extend(Shape::dashed_line(
                &[Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                Stroke::new(1.0, tone::gray(96)),
                3.0,
                3.0,
            ));
            if let Some(y) = y_at(base_points, stops) {
                painter.circle_filled(Pos2::new(x, to_y(y)), 2.5, tone::gray(140));
            }
            if let Some(y) = y_at(tone_points, stops) {
                let p = Pos2::new(x, to_y(y));
                painter.circle_filled(p, 3.5, accent.to_opaque());
                painter.circle_stroke(p, 3.5, Stroke::new(1.0, tone::gray(250)));
            }
            painter.text(
                Pos2::new(rect.left() + 6.0, rect.top() + 8.0),
                Align2::LEFT_CENTER,
                format!("{stops:+.1} stops"),
                FontId::proportional(text::MICRO),
                tone::gray(170),
            );
        }
    }
    painter.rect_stroke(
        rect,
        4.0,
        Stroke::new(1.0, tone::gray(32)),
        StrokeKind::Inside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A same-shape curve morphs smoothly: strictly toward the target
    /// each frame, settled exactly on it within a second of frames.
    #[test]
    fn curve_morph_converges_on_the_target() {
        let a: Vec<[f64; 2]> = (0..35).map(|i| [i as f64 / 4.0 - 6.0, 0.2]).collect();
        let b: Vec<[f64; 2]> = (0..35).map(|i| [i as f64 / 4.0 - 6.0, 0.8]).collect();
        let mut morph = CurveMorph::new();
        // The first target is taken at once (nothing to morph from).
        assert!(!morph.toward(&a, 1.0 / 60.0));
        assert_eq!(morph.shown, a);
        // Then it approaches, closer every frame.
        let mut last = 0.6f64;
        let mut frames = 0;
        while morph.toward(&b, 1.0 / 60.0) {
            let gap = (morph.shown[0][1] - b[0][1]).abs();
            assert!(gap < last, "did not approach: {gap} after {last}");
            last = gap;
            frames += 1;
            assert!(frames < 60, "did not settle within a second");
        }
        assert_eq!(morph.shown, b, "settling lands exactly on the target");
    }

    /// A target with a different point count is taken at once.
    #[test]
    fn curve_morph_snaps_between_shapes() {
        let a = vec![[0.0, 0.1], [1.0, 0.2]];
        let b = vec![[0.0, 0.5], [0.5, 0.6], [1.0, 0.7]];
        let mut morph = CurveMorph::new();
        morph.toward(&a, 1.0 / 60.0);
        assert!(!morph.toward(&b, 1.0 / 60.0));
        assert_eq!(morph.shown, b);
    }

    /// The hover dot interpolates the plotted polylines.
    #[test]
    fn hover_reads_the_curve_between_points() {
        let curve = [[-2.0, 0.0], [0.0, 0.5], [2.0, 0.7]];
        assert_eq!(y_at(&curve, -1.0), Some(0.25));
        assert_eq!(y_at(&curve, 0.0), Some(0.5));
        assert_eq!(y_at(&curve, 1.0), Some(0.6));
        assert_eq!(y_at(&curve, 3.0), None);
    }

    /// The EI readout follows the camera convention: overexposing rates
    /// the film slower, in standard third-stop numbers.
    #[test]
    fn ei_follows_exposure_in_thirds() {
        assert_eq!(ei_for(400, 0.0), 400);
        assert_eq!(ei_for(400, 1.0), 200);
        assert_eq!(ei_for(400, -1.0), 800);
        assert_eq!(ei_for(400, 1.0 / 3.0), 320);
        assert_eq!(ei_for(400, -1.0 / 3.0), 500);
        assert_eq!(ei_for(160, 2.0 / 3.0), 100);
        assert_eq!(ei_for(64, -2.0 / 3.0), 100);
        assert_eq!(ei_for(100, 2.0), 25);
        // Off-grid exposures snap to the nearest standard EI.
        assert_eq!(ei_for(400, 0.1), 400);
        assert_eq!(ei_for(400, 0.25), 320);
        // The series never runs out inside the dial's range.
        for iso in [64u32, 100, 125, 160, 200, 400, 800] {
            for third in -6..=6 {
                let ei = ei_for(iso, third as f64 / 3.0);
                assert!(EI_SERIES.contains(&ei), "{iso} at {third}/3 gave {ei}");
            }
        }
    }

    /// Scrub snapping lands on thirds exactly.
    #[test]
    fn dial_snaps_to_thirds() {
        assert_eq!(snap_thirds(0.34), 1.0 / 3.0);
        assert_eq!(snap_thirds(-0.5), -2.0 / 3.0);
        assert_eq!(snap_thirds(0.0), 0.0);
        assert_eq!(snap_thirds(1.99), 2.0);
    }
}
