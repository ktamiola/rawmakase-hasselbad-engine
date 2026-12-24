//! The filmstrip: all sixteen films as frames of the open photo along
//! the window's bottom edge, in the style of a developed strip of 120
//! film — edge lettering with a frame number above each frame, film-base
//! grey behind, groups (color negative, slide, black and white) set off
//! by rotated captions. The selected frame lifts and carries the film's
//! accent.

use super::theme::{self, text, tone};
use super::{FilmWindow, Loaded};
use eframe::egui::{
    self, epaint::TextShape, Align, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke,
    StrokeKind, Vec2,
};
use hb_film::manifest::Manifest;

/// The strip panel's height.
pub(super) const HEIGHT: f32 = 116.0;
/// A frame's image, 4:3 like the tiles.
const FRAME_W: f32 = 96.0;
const FRAME_H: f32 = 72.0;
/// The edge-lettering band above the image, and the markers band below.
const BAND: f32 = 14.0;

impl FilmWindow {
    pub(super) fn filmstrip_ui(
        &mut self,
        ui: &mut egui::Ui,
        manifest: &Manifest,
        loaded: Option<&Loaded>,
    ) {
        egui::ScrollArea::horizontal()
            .id_salt("filmstrip")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add_space(8.0);
                    let mut last_kind = "";
                    for index in 0..manifest.films.len() {
                        if manifest.films[index].kind != last_kind {
                            last_kind = &manifest.films[index].kind;
                            group_cell(ui, manifest.films[index].kind_title());
                        }
                        self.frame_cell(ui, manifest, index, loaded);
                    }
                    ui.add_space(8.0);
                });
            });
    }

    fn frame_cell(
        &mut self,
        ui: &mut egui::Ui,
        manifest: &Manifest,
        index: usize,
        loaded: Option<&Loaded>,
    ) {
        let film = &manifest.films[index];
        let selected = index == self.selected;
        let is_loaded = loaded.is_some_and(|l| l.film_id == film.id);
        let cell_h = BAND + 2.0 + FRAME_H + 2.0 + BAND;
        let (cell, response) =
            ui.allocate_exact_size(Vec2::new(FRAME_W, cell_h), Sense::click());
        if response.clicked() {
            self.selected = index;
        }
        // A double click loads the film, like Enter.
        if response.double_clicked() && self.busy.lock().unwrap().is_none() {
            self.selected = index;
            let film = film.clone();
            let look = self.current_look(manifest);
            self.load_film(ui.ctx(), manifest, &film, &look);
        }
        if selected && self.scroll_to_selected {
            self.scroll_to_selected = false;
            ui.scroll_to_rect(cell.expand2(Vec2::new(32.0, 0.0)), Some(Align::Center));
        }
        let film = &manifest.films[index];
        let painter = ui.painter();

        // The film's edges: hairlines running with the strip.
        for y in [cell.top() + BAND, cell.bottom() - BAND] {
            painter.hline(
                (cell.left() - 4.0)..=(cell.right() + 4.0),
                y,
                Stroke::new(1.0, tone::gray(32)),
            );
        }

        // Edge lettering: frame number and film name.
        painter
            .with_clip_rect(Rect::from_min_max(cell.min, Pos2::new(cell.right(), cell.top() + BAND)))
            .text(
                Pos2::new(cell.left() + 1.0, cell.top() + BAND / 2.0),
                Align2::LEFT_CENTER,
                format!("{:02}  {}", index + 1, film.name.to_uppercase()),
                FontId::proportional(text::MICRO),
                if selected {
                    tone::gray(200)
                } else {
                    tone::gray(125)
                },
            );

        // The frame itself; the selected one lifts.
        let lift = if selected { 3.0 } else { 0.0 };
        let img = Rect::from_min_size(
            Pos2::new(cell.left(), cell.top() + BAND + 2.0 - lift),
            Vec2::new(FRAME_W, FRAME_H),
        );
        let look = &film.looks[0].look;
        match self.textures.get(look) {
            Some(tex) => {
                let tint = if selected {
                    Color32::WHITE
                } else {
                    tone::gray(212)
                };
                painter.image(tex.id(), img, cover_uv(tex.size_vec2(), FRAME_W / FRAME_H), tint);
            }
            None => {
                painter.rect_filled(img, 2.0, tone::gray(26));
                painter.text(
                    img.center(),
                    Align2::CENTER_CENTER,
                    "·",
                    FontId::proportional(text::LABEL),
                    tone::gray(110),
                );
            }
        }
        if selected {
            painter.rect_stroke(
                img.expand(1.0),
                2.0,
                Stroke::new(1.5, theme::accent(&film.id)),
                StrokeKind::Outside,
            );
        } else if response.hovered() {
            painter.rect_stroke(
                img.expand(0.5),
                2.0,
                Stroke::new(1.0, tone::gray(82)),
                StrokeKind::Outside,
            );
        }

        // Markers under the frame.
        if is_loaded {
            painter.circle_filled(
                Pos2::new(cell.left() + 3.0, cell.bottom() - BAND / 2.0),
                2.5,
                tone::gray(236),
            );
            painter.text(
                Pos2::new(cell.left() + 9.0, cell.bottom() - BAND / 2.0),
                Align2::LEFT_CENTER,
                "LOADED",
                FontId::proportional(text::MICRO),
                tone::gray(200),
            );
        }
        if film.discontinued() {
            painter.text(
                Pos2::new(cell.right(), cell.bottom() - BAND / 2.0),
                Align2::RIGHT_CENTER,
                "DISC.",
                FontId::proportional(text::MICRO),
                tone::WARNING.gamma_multiply(0.8),
            );
        }
    }
}

/// A group's caption, rotated along the strip like edge printing,
/// reading bottom-up.
fn group_cell(ui: &mut egui::Ui, title: &str) {
    let cell_h = BAND + 2.0 + FRAME_H + 2.0 + BAND;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(24.0, cell_h), Sense::hover());
    let painter = ui.painter();
    let galley = painter.layout_no_wrap(
        title.to_uppercase(),
        FontId::proportional(text::MICRO),
        tone::gray(125),
    );
    // The pivot is the galley's top-left; for a -90° turn, centering the
    // rotated text on the cell puts the pivot half a height left and
    // half a width below the center.
    let size = galley.size();
    let pos = Pos2::new(
        rect.center().x - size.y / 2.0,
        rect.center().y + size.x / 2.0,
    );
    painter.add(Shape::Text(
        TextShape::new(pos, galley, tone::gray(125)).with_angle(-std::f32::consts::FRAC_PI_2),
    ));
}

/// The texture region that covers a frame of `frame_aspect` without
/// stretching: the photo's center crop.
fn cover_uv(tex_size: Vec2, frame_aspect: f32) -> Rect {
    let tex_aspect = tex_size.x / tex_size.y.max(1.0);
    if tex_aspect > frame_aspect {
        let m = (1.0 - frame_aspect / tex_aspect) / 2.0;
        Rect::from_min_max(Pos2::new(m, 0.0), Pos2::new(1.0 - m, 1.0))
    } else {
        let m = (1.0 - tex_aspect / frame_aspect) / 2.0;
        Rect::from_min_max(Pos2::new(0.0, m), Pos2::new(1.0, 1.0 - m))
    }
}
