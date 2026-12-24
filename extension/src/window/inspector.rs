//! The inspector: the selected film's page beside the stage. The name
//! and character up top, the film-back slot and the actions, the filter
//! and grain choices, the tone response (morphing from film to film,
//! filled with the film's accent, marking the tone under the stage's
//! pointer), then the datasheet facts, the source and the credits.

use super::theme::{self, text, tone};
use super::{FilmWindow, GrainChoice, Loaded};
use eframe::egui::{
    self, Align2, Color32, FontId, Mesh, Pos2, Sense, Shape, Stroke, StrokeKind, Vec2,
};
use hb_film::manifest::Manifest;

/// The inspector panel's width.
pub(super) const WIDTH: f32 = 300.0;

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

impl FilmWindow {
    pub(super) fn inspector_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        manifest: &Manifest,
        loaded: Option<&Loaded>,
    ) {
        let film = self.current_film(manifest).clone();
        let filter_ix = (*self.filters.get(&film.id).unwrap_or(&0)).min(film.looks.len() - 1);
        let look = film.looks[filter_ix].look.clone();
        let accent = theme::accent(&film.id);
        // Pin the column: one over-wide row must not widen the scroll
        // content and shift every later frame's layout.
        ui.set_width(WIDTH - 32.0);

        // --- The film's name and character. ---
        ui.label(
            egui::RichText::new(&film.name)
                .size(text::DISPLAY)
                .strong()
                .color(tone::gray(236)),
        );
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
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

        // --- The compact figures: ISO, process, year. ---
        figures(
            ui,
            &[
                (&film.iso.to_string(), "ISO"),
                (&film.process, "PROCESS"),
                (&film.introduced.to_string(), "SINCE"),
            ],
        );
        ui.add_space(12.0);

        // --- The film-back slot: red empty, white loaded. ---
        let slot_t = ctx.animate_bool_with_time(
            egui::Id::new("film-back-slot"),
            loaded.is_some(),
            0.25,
        );
        film_back_slot(ui, slot_t, loaded.map(|l| (l.look.as_str(), l.grain)));
        ui.add_space(8.0);

        // --- Load and unload. ---
        let busy = self.busy.lock().unwrap().is_some();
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
            .fill(accent)
            .min_size(Vec2::new(ui.available_width(), 30.0)),
        );
        if load.hovered() {
            ui.painter().rect_stroke(
                load.rect,
                4.0,
                Stroke::new(1.0, theme::accent_hover(&film.id)),
                StrokeKind::Inside,
            );
        }
        if load.clicked() {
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

        // --- Filter and grain. ---
        if film.looks.len() > 1 {
            // Wrapped: four filter chips flow onto a second line in this
            // narrow pane.
            ui.horizontal_wrapped(|ui| {
                spec_label(ui, "FILTER");
                for (i, entry) in film.looks.iter().enumerate() {
                    let on = i == filter_ix;
                    if segment(ui, &entry.filter, on, accent) && !on {
                        self.filters.insert(film.id.clone(), i);
                    }
                }
            });
            ui.add_space(4.0);
        }
        ui.horizontal_wrapped(|ui| {
            spec_label(ui, "GRAIN");
            for choice in GrainChoice::ALL {
                let on = self.grain == choice;
                if segment(ui, choice.title(), on, accent) && !on {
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
        });
        let g = match self.grain {
            GrainChoice::Off => None,
            GrainChoice::G6x6 => Some(&film.grain.g6x6),
            GrainChoice::G35 => Some(&film.grain.g35),
        };
        if let Some(g) = g {
            ui.label(
                egui::RichText::new(format!(
                    "Amount {} · Size {} · previews show 6x6",
                    g.amount, g.size
                ))
                .size(text::MICRO)
                .color(tone::gray(125)),
            );
        }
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
        ui.add_space(8.0);
    }
}

/// A row of value-over-caption figures, sharing the width evenly. A
/// value too wide for its column ("B&W negative") steps down a size
/// rather than running into its neighbour.
fn figures(ui: &mut egui::Ui, items: &[(&str, &str)]) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::hover());
    let painter = ui.painter();
    let col = rect.width() / items.len() as f32;
    for (i, (value, caption)) in items.iter().enumerate() {
        let x = rect.left() + col * i as f32;
        let mut font = FontId::proportional(text::TITLE);
        let wide = painter
            .layout_no_wrap(value.to_string(), font.clone(), tone::gray(236))
            .size()
            .x
            > col - 10.0;
        if wide {
            font = FontId::proportional(text::LABEL);
        }
        painter.text(
            Pos2::new(x, rect.top() + 9.0),
            Align2::LEFT_CENTER,
            value,
            font,
            tone::gray(236),
        );
        painter.text(
            Pos2::new(x, rect.bottom() - 7.0),
            Align2::LEFT_CENTER,
            caption,
            FontId::proportional(text::MICRO),
            tone::gray(125),
        );
    }
}

/// The film-back reminder slot, full width: white with the film's name
/// when loaded, signal red when empty, animating between the two like
/// the slide being swapped. `t` is the loaded animation, 0 empty, 1
/// loaded.
fn film_back_slot(ui: &mut egui::Ui, t: f32, loaded: Option<(&str, GrainChoice)>) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 52.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 3.0, tone::gray(15));
    let slot = rect.shrink(4.0);
    painter.rect_filled(slot, 2.0, theme::mix(tone::SLOT_EMPTY, tone::SLOT_LOADED, t));
    if let Some((look, grain)) = loaded {
        let ink = |c: Color32| c.gamma_multiply(t);
        painter.text(
            Pos2::new(slot.left() + 8.0, slot.top() + 14.0),
            Align2::LEFT_CENTER,
            look,
            FontId::proportional(text::LABEL),
            ink(Color32::from_gray(20)),
        );
        painter.text(
            Pos2::new(slot.left() + 8.0, slot.bottom() - 11.0),
            Align2::LEFT_CENTER,
            format!("LOADED · GRAIN {}", grain.title().to_uppercase()),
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
}
