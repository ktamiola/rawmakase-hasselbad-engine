//! The contact sheet: every film at once, as cards on a grid where the
//! stage normally is (G flips between them, Esc comes back). A browse
//! bar narrows it to color negative, slide, black and white or the
//! favorites; the same filter steers the arrow keys. Click selects,
//! a double click loads, exactly like the strip.

use super::theme::{self, text, tone};
use super::{Browse, FilmWindow, Loaded};
use eframe::egui::{
    self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2,
};
use hb_film::manifest::Manifest;

/// The grid's columns for a width: cells aim for 190 points and the
/// count follows the window, never under two.
fn columns(avail_w: f32) -> (usize, f32) {
    let gap = 14.0;
    let target = 190.0;
    let cols = (((avail_w + gap) / (target + gap)).floor() as usize).max(2);
    let cell_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).max(120.0);
    (cols, cell_w)
}

impl FilmWindow {
    pub(super) fn contact_ui(
        &mut self,
        ui: &mut egui::Ui,
        manifest: &Manifest,
        loaded: Option<&Loaded>,
    ) {
        let margin = 14.0;
        // --- The browse bar. ---
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(margin);
            ui.label(
                egui::RichText::new("BROWSE")
                    .size(text::MICRO)
                    .color(tone::gray(125)),
            );
            ui.add_space(4.0);
            for browse in Browse::ALL {
                let count = manifest
                    .films
                    .iter()
                    .filter(|f| browse.admits(f, &self.favorites))
                    .count();
                let title = format!("{} {count}", browse.title());
                if browse_chip(ui, &title, self.browse == browse) {
                    self.browse = browse;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(margin);
                ui.label(
                    egui::RichText::new("G / ESC — BACK TO THE STAGE · F — FAVORITE")
                        .size(text::MICRO)
                        .color(tone::gray(110)),
                );
            });
        });
        ui.add_space(8.0);

        // --- The sheet. ---
        let aspect = self
            .textures
            .get(&manifest.unload_preset)
            .map(|t| {
                let s = t.size_vec2();
                s.x / s.y.max(1.0)
            })
            .unwrap_or(4.0 / 3.0)
            .clamp(0.45, 2.4);
        let indexes: Vec<usize> = (0..manifest.films.len())
            .filter(|ix| self.browse.admits(&manifest.films[*ix], &self.favorites))
            .collect();
        if indexes.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    egui::RichText::new(match self.browse {
                        Browse::Favorites => "No favorites yet — press F on a film.",
                        _ => "Nothing here.",
                    })
                    .size(text::SMALL)
                    .color(tone::gray(140)),
                );
            });
            return;
        }
        let (cols, cell_w) = columns(ui.available_width() - 2.0 * margin);
        egui::ScrollArea::vertical()
            .id_salt("contact")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(2.0);
                let mut last_kind = "";
                let mut row: Vec<usize> = Vec::with_capacity(cols);
                let mut rows: Vec<(Option<&str>, Vec<usize>)> = Vec::new();
                // Group headers only while browsing everything; a filter
                // is its own header.
                for &ix in &indexes {
                    let kind = manifest.films[ix].kind.as_str();
                    if self.browse == Browse::All && kind != last_kind {
                        if !row.is_empty() {
                            rows.push((None, std::mem::take(&mut row)));
                        }
                        last_kind = kind;
                        rows.push((Some(kind), Vec::new()));
                    }
                    row.push(ix);
                    if row.len() == cols {
                        rows.push((None, std::mem::take(&mut row)));
                    }
                }
                if !row.is_empty() {
                    rows.push((None, row));
                }
                for (header, row) in rows {
                    if let Some(kind) = header {
                        let title = manifest
                            .films
                            .iter()
                            .find(|f| f.kind == kind)
                            .map(|f| f.kind_title().to_uppercase())
                            .unwrap_or_default();
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.add_space(margin);
                            ui.label(
                                egui::RichText::new(title)
                                    .size(text::MICRO)
                                    .color(tone::gray(140)),
                            );
                        });
                        ui.add_space(2.0);
                        continue;
                    }
                    if row.is_empty() {
                        continue;
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 14.0;
                        ui.add_space(margin);
                        for ix in row {
                            self.sheet_cell(ui, manifest, ix, loaded, cell_w, aspect);
                        }
                    });
                    ui.add_space(14.0);
                }
                ui.add_space(6.0);
            });
    }

    fn sheet_cell(
        &mut self,
        ui: &mut egui::Ui,
        manifest: &Manifest,
        index: usize,
        loaded: Option<&Loaded>,
        cell_w: f32,
        aspect: f32,
    ) {
        let film = &manifest.films[index];
        let selected = index == self.selected;
        let is_loaded = loaded.is_some_and(|l| l.film_id == film.id);
        let favorite = self.favorites.contains(&film.id);
        let accent = theme::accent(&film.id);
        let img_w = cell_w - 12.0;
        let img_h = img_w / aspect;
        let cell_h = img_h + 50.0;
        let (cell, response) =
            ui.allocate_exact_size(Vec2::new(cell_w, cell_h), Sense::click());
        if response.clicked() {
            self.selected = index;
        }
        if response.double_clicked() && self.busy.lock().unwrap().is_none() {
            self.selected = index;
            let film = film.clone();
            let look = self.current_look(manifest);
            self.load_film(ui.ctx(), manifest, &film, &look);
        }
        if selected && self.scroll_to_selected {
            ui.scroll_to_rect(cell.expand(24.0), Some(egui::Align::Center));
        }
        let film = &manifest.films[index];
        let painter = ui.painter();

        // The card: the group's film base as the mat.
        painter.rect_filled(cell, 4.0, super::filmstrip::rebate(&film.kind));
        let img = Rect::from_min_size(
            Pos2::new(cell.left() + 6.0, cell.top() + 6.0),
            Vec2::new(img_w, img_h),
        );
        let look = {
            let ix = (*self.filters.get(&film.id).unwrap_or(&0)).min(film.looks.len() - 1);
            &film.looks[ix].look
        };
        let tint = if selected || response.hovered() {
            Color32::WHITE
        } else {
            tone::gray(225)
        };
        let target_px = img.width() * ui.ctx().pixels_per_point();
        let pick = |name: &str| {
            let thumb = format!("thumb/{name}");
            if target_px <= crate::tiles::THUMB_EDGE as f32 * 0.92 {
                self.textures.get(&thumb).or_else(|| self.textures.get(name))
            } else {
                self.textures.get(name)
            }
        };
        match pick(look) {
            Some(tex) => {
                let base = pick(&manifest.unload_preset)
                    .filter(|_| self.strength < 100)
                    .map(|t| t.id());
                match base {
                    Some(base_id) => {
                        painter.image(base_id, img, UV, tint);
                        painter.image(
                            tex.id(),
                            img,
                            UV,
                            tint.gamma_multiply(self.strength as f32 / 100.0),
                        );
                    }
                    None => {
                        painter.image(tex.id(), img, UV, tint);
                    }
                }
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

        // The caption: number and name, ISO; marks on the second line.
        let ink = super::filmstrip::edge_ink(&film.kind, selected || response.hovered());
        let name_y = img.bottom() + 12.0;
        painter.text(
            Pos2::new(img.left() + 1.0, name_y),
            Align2::LEFT_CENTER,
            format!("{:02}  {}", index + 1, film.name.to_uppercase()),
            theme::condensed_bold(text::LABEL),
            ink,
        );
        painter.text(
            Pos2::new(img.right(), name_y),
            Align2::RIGHT_CENTER,
            format!("ISO {}", film.iso),
            theme::condensed(text::MICRO),
            ink.gamma_multiply(0.85),
        );
        let marks_y = img.bottom() + 30.0;
        if let Some(maker) = super::logos::Maker::of(&film.maker) {
            self.logos.draw(
                ui.ctx(),
                painter,
                maker,
                Pos2::new(img.left() + 1.0, marks_y),
                8.0,
                ink.gamma_multiply(0.8),
            );
        }
        let mut right = img.right();
        let marker_font = theme::condensed(text::MICRO);
        if is_loaded {
            let r = painter.text(
                Pos2::new(right, marks_y),
                Align2::RIGHT_CENTER,
                "LOADED",
                marker_font.clone(),
                tone::gray(236),
            );
            painter.circle_filled(Pos2::new(r.left() - 7.0, marks_y), 2.5, tone::gray(236));
            right = r.left() - 16.0;
        }
        if favorite {
            let r = painter.text(
                Pos2::new(right, marks_y),
                Align2::RIGHT_CENTER,
                "FAV",
                marker_font.clone(),
                accent.gamma_multiply(1.4).to_opaque(),
            );
            right = r.left() - 8.0;
        }
        if film.discontinued() {
            painter.text(
                Pos2::new(right, marks_y),
                Align2::RIGHT_CENTER,
                "DISC.",
                marker_font,
                tone::WARNING.gamma_multiply(0.8),
            );
        }

        if selected {
            painter.rect_stroke(
                cell,
                4.0,
                Stroke::new(1.5, accent),
                StrokeKind::Outside,
            );
        } else if response.hovered() {
            painter.rect_stroke(
                cell,
                4.0,
                Stroke::new(1.0, tone::gray(120)),
                StrokeKind::Outside,
            );
        }
    }
}

const UV: Rect = Rect {
    min: Pos2::ZERO,
    max: Pos2::new(1.0, 1.0),
};

/// A browse-filter chip; the active one is lifted.
fn browse_chip(ui: &mut egui::Ui, title: &str, on: bool) -> bool {
    let width = 18.0 + title.len() as f32 * 5.6;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 20.0), Sense::click());
    let fill = if on {
        tone::gray(59)
    } else if response.hovered() {
        tone::gray(43)
    } else {
        tone::gray(30)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 10.0, fill);
    if on {
        painter.rect_stroke(
            rect,
            10.0,
            Stroke::new(1.0, tone::gray(96)),
            StrokeKind::Inside,
        );
    }
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(text::MICRO),
        if on { tone::gray(236) } else { tone::gray(160) },
    );
    response.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Columns follow the width: never fewer than two, cells near their
    /// target, and the row always fills the width it was given.
    #[test]
    fn columns_follow_the_width() {
        let (c1, w1) = columns(400.0);
        assert_eq!(c1, 2);
        assert!(w1 > 190.0);
        let (c2, w2) = columns(900.0);
        assert!(c2 >= 4);
        assert!((150.0..=240.0).contains(&w2));
        let (c3, _) = columns(1700.0);
        assert!(c3 > c2);
        // The cells plus gaps never exceed the width.
        for avail in [400.0f32, 650.0, 900.0, 1280.0, 1700.0] {
            let (c, w) = columns(avail);
            let used = c as f32 * w + (c as f32 - 1.0) * 14.0;
            assert!(used <= avail + 0.5, "{used} > {avail}");
        }
    }
}
