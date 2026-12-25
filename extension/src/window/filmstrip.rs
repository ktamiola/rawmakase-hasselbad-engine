//! The filmstrip: all sixteen films as frames of the open photo along
//! the window's bottom edge, in the style of a developed strip of 120
//! film. Each group (color negative, slide, black and white) sits on its
//! own rebate — the orange-brown of C-41 film base, a slide's near-black,
//! a silver grey — with edge lettering above each frame (frame number,
//! maker, film) and markers below (LOADED, the chosen filter, DISC.,
//! FAV). The strip's top edge drags to resize it; frames follow the
//! height and the photo's own aspect. Frames show the chosen filter and
//! strength, and the selected frame carries the film's accent.

use super::theme::{self, text, tone};
use super::{FilmWindow, Loaded};
use eframe::egui::{
    self, epaint::TextShape, Align, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke,
    StrokeKind, Vec2,
};
use hb_film::manifest::{Manifest, ManifestFilm};

/// The strip panel's height range; its top edge drags between these.
pub(super) const MIN_HEIGHT: f32 = 96.0;
pub(super) const MAX_HEIGHT: f32 = 260.0;
/// The edge-lettering band above the frames, and the markers band below.
const BAND: f32 = 15.0;

/// The film-base grey behind a group's frames.
pub(super) fn rebate(kind: &str) -> Color32 {
    match kind {
        // The orange mask of developed C-41 base, kept dark.
        "color-negative" => Color32::from_rgb(47, 31, 21),
        // Slide film's base is nearly clear; mounted it reads black.
        "slide" => Color32::from_rgb(13, 13, 15),
        _ => Color32::from_rgb(27, 27, 28),
    }
}

/// Edge lettering ink for a rebate: warm on the orange mask, neutral
/// elsewhere; `lit` for the selected frame.
pub(super) fn edge_ink(kind: &str, lit: bool) -> Color32 {
    let base = match kind {
        "color-negative" => Color32::from_rgb(214, 192, 150),
        _ => Color32::from_gray(200),
    };
    if lit {
        base
    } else {
        base.gamma_multiply(0.55)
    }
}

/// What the strip works out once per frame from the panel's size and the
/// photo's aspect.
#[derive(Clone, Copy, PartialEq, Debug)]
struct StripLayout {
    cell_w: f32,
    cell_h: f32,
    frame_w: f32,
    frame_h: f32,
}

/// Frames follow the strip's height and keep the photo's aspect, within
/// sane widths so sixteen portrait frames don't shrink to slivers.
fn layout(available_h: f32, photo_aspect: f32) -> StripLayout {
    let cell_h = (available_h - 10.0).max(60.0);
    let frame_h = (cell_h - 2.0 * BAND - 4.0).max(36.0);
    let aspect = photo_aspect.clamp(0.45, 2.4);
    let frame_w = (frame_h * aspect).clamp(56.0, 460.0);
    StripLayout {
        cell_w: frame_w + 14.0,
        cell_h,
        frame_w,
        frame_h,
    }
}

impl FilmWindow {
    pub(super) fn filmstrip_ui(
        &mut self,
        ui: &mut egui::Ui,
        manifest: &Manifest,
        loaded: Option<&Loaded>,
    ) {
        // The photo's aspect, from the base tile (any look tile agrees).
        let aspect = self
            .textures
            .get(&manifest.unload_preset)
            .map(|t| {
                let s = t.size_vec2();
                s.x / s.y.max(1.0)
            })
            .unwrap_or(4.0 / 3.0);
        let l = layout(ui.available_height(), aspect);
        egui::ScrollArea::horizontal()
            .id_salt("filmstrip")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(8.0);
                    let mut last_kind = "";
                    for index in 0..manifest.films.len() {
                        if manifest.films[index].kind != last_kind {
                            if !last_kind.is_empty() {
                                ui.add_space(6.0);
                            }
                            last_kind = &manifest.films[index].kind;
                            group_cell(ui, &manifest.films[index], l);
                        }
                        self.frame_cell(ui, manifest, index, loaded, l);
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
        l: StripLayout,
    ) {
        let film = &manifest.films[index];
        let selected = index == self.selected;
        let is_loaded = loaded.is_some_and(|f| f.film_id == film.id);
        let admitted = self.browse.admits(film, &self.favorites);
        let favorite = self.favorites.contains(&film.id);
        let (cell, response) =
            ui.allocate_exact_size(Vec2::new(l.cell_w, l.cell_h), Sense::click());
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
            // The flag clears centrally once every panel had its scroll.
            ui.scroll_to_rect(cell.expand2(Vec2::new(32.0, 0.0)), Some(Align::Center));
        }
        let film = &manifest.films[index];
        let painter = ui.painter();

        // The group's film base behind everything, and its edges.
        painter.rect_filled(cell, 0.0, rebate(&film.kind));
        for y in [cell.top() + BAND, cell.bottom() - BAND] {
            painter.hline(
                cell.x_range(),
                y,
                Stroke::new(1.0, Color32::from_black_alpha(90)),
            );
        }

        let lit = selected || response.hovered();
        let ink = edge_ink(&film.kind, lit && admitted);
        let dim_ink = ink.gamma_multiply(0.85);

        // Edge lettering: frame number, maker and film, in whatever
        // length fits this frame.
        let font = theme::condensed(text::MICRO + 1.0);
        let number = format!("{:02}", index + 1);
        let candidates = [
            format!(
                "{number}  {} {}",
                film.maker.to_uppercase(),
                film.name.to_uppercase()
            ),
            format!("{number}  {}", film.name.to_uppercase()),
            number.clone(),
        ];
        let room = l.frame_w;
        let lettering = candidates
            .iter()
            .find(|c| {
                painter
                    .layout_no_wrap((*c).clone(), font.clone(), ink)
                    .size()
                    .x
                    <= room
            })
            .unwrap_or(&candidates[2]);
        painter.text(
            Pos2::new(cell.left() + 7.0, cell.top() + BAND / 2.0),
            Align2::LEFT_CENTER,
            lettering,
            font.clone(),
            ink,
        );

        // The frame itself. Selection zooms it a touch, animated.
        let t = ui
            .ctx()
            .animate_bool_with_time(ui.id().with(("frame", index)), selected, 0.12);
        let grow = 1.0 + 0.025 * t;
        let img = Rect::from_center_size(
            Pos2::new(cell.center().x, cell.top() + BAND + 2.0 + l.frame_h / 2.0),
            Vec2::new(l.frame_w * grow, l.frame_h * grow),
        );
        let look = {
            let ix = (*self.filters.get(&film.id).unwrap_or(&0)).min(film.looks.len() - 1);
            &film.looks[ix].look
        };
        // The strip-sized copy when the frame is small enough for it.
        let target_px = img.width() * ui.ctx().pixels_per_point();
        let pick = |name: &str| {
            let thumb = format!("thumb/{name}");
            if target_px <= tiles_thumb_limit() {
                self.textures.get(&thumb).or_else(|| self.textures.get(name))
            } else {
                self.textures.get(name)
            }
        };
        let tint = if !admitted {
            tone::gray(110)
        } else if lit {
            Color32::WHITE
        } else {
            tone::gray(225)
        };
        match pick(look) {
            Some(tex) => {
                let uv = cover_uv(tex.size_vec2(), img.width() / img.height());
                // Strength shows here too: the base under the film at
                // the chosen opacity.
                let base = pick(&manifest.unload_preset)
                    .filter(|_| self.strength < 100)
                    .map(|t| (t.id(), cover_uv(t.size_vec2(), img.width() / img.height())));
                match base {
                    Some((base_id, base_uv)) => {
                        painter.image(base_id, img, base_uv, tint);
                        painter.image(
                            tex.id(),
                            img,
                            uv,
                            tint.gamma_multiply(self.strength as f32 / 100.0),
                        );
                    }
                    None => {
                        painter.image(tex.id(), img, uv, tint);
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
                Stroke::new(1.0, tone::gray(120)),
                StrokeKind::Outside,
            );
        }

        // Markers under the frame: LOADED or the chosen filter left,
        // FAV / DISC. / the maker's mark right.
        let marker_font = theme::condensed(text::MICRO);
        let marker_y = cell.bottom() - BAND / 2.0;
        if is_loaded {
            painter.circle_filled(Pos2::new(cell.left() + 9.0, marker_y), 2.5, tone::gray(236));
            painter.text(
                Pos2::new(cell.left() + 15.0, marker_y),
                Align2::LEFT_CENTER,
                "LOADED",
                marker_font.clone(),
                ink,
            );
        } else if let Some(filter) = self
            .filters
            .get(&film.id)
            .filter(|ix| **ix > 0)
            .and_then(|ix| film.looks.get(*ix))
        {
            painter.text(
                Pos2::new(cell.left() + 7.0, marker_y),
                Align2::LEFT_CENTER,
                short_filter(&filter.filter).to_uppercase(),
                marker_font.clone(),
                dim_ink,
            );
        }
        let mut right = cell.right() - 7.0;
        if favorite {
            let r = painter.text(
                Pos2::new(right, marker_y),
                Align2::RIGHT_CENTER,
                "FAV",
                marker_font.clone(),
                theme::accent(&film.id).gamma_multiply(1.4).to_opaque(),
            );
            right = r.left() - 8.0;
        }
        if film.discontinued() {
            painter.text(
                Pos2::new(right, marker_y),
                Align2::RIGHT_CENTER,
                "DISC.",
                marker_font,
                tone::WARNING.gamma_multiply(0.8),
            );
        }
        // The maker needs no mark down here: the edge lettering above
        // the frame already prints it, and at this size a mark would be
        // a blob.
    }
}

/// The widest frame (in physical pixels) the strip-sized copy still
/// covers without upscaling past its own detail.
fn tiles_thumb_limit() -> f32 {
    crate::tiles::THUMB_EDGE as f32 * 0.92
}

/// "Yellow (8)" reads as "+YEL 8" on a narrow band.
fn short_filter(filter: &str) -> String {
    match filter.split_whitespace().next().unwrap_or(filter) {
        "Yellow" => "+YEL".into(),
        "Orange" => "+ORA".into(),
        "Red" => "+RED".into(),
        other => format!("+{other}"),
    }
}

/// A group's caption, rotated along the strip like edge printing,
/// reading bottom-up; a short form when the strip is low.
fn group_cell(ui: &mut egui::Ui, film: &ManifestFilm, l: StripLayout) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(24.0, l.cell_h), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, rebate(&film.kind).gamma_multiply(0.75));
    let ink = edge_ink(&film.kind, false);
    let font = theme::condensed(text::MICRO);
    let mut title = film.kind_title().to_uppercase();
    let fits = |t: &str| {
        painter
            .layout_no_wrap(t.to_string(), font.clone(), ink)
            .size()
            .x
            <= l.cell_h - 10.0
    };
    if !fits(&title) {
        title = match film.kind.as_str() {
            "color-negative" => "COLOR NEG".into(),
            "slide" => "SLIDE".into(),
            _ => "B&W".into(),
        };
        if !fits(&title) {
            title.clear();
        }
    }
    if title.is_empty() {
        return;
    }
    let galley = painter.layout_no_wrap(title, font, ink);
    // The pivot is the galley's top-left; for a -90° turn, centering the
    // rotated text on the cell puts the pivot half a height left and
    // half a width below the center.
    let size = galley.size();
    let pos = Pos2::new(
        rect.center().x - size.y / 2.0,
        rect.center().y + size.x / 2.0,
    );
    painter.add(Shape::Text(
        TextShape::new(pos, galley, ink).with_angle(-std::f32::consts::FRAC_PI_2),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames grow with the strip and keep the photo's aspect; extremes
    /// stay usable.
    #[test]
    fn frames_follow_height_and_aspect() {
        let landscape = layout(130.0, 4.0 / 3.0);
        assert!(landscape.frame_h > 70.0 && landscape.frame_h < 95.0);
        assert!((landscape.frame_w / landscape.frame_h - 4.0 / 3.0).abs() < 0.01);
        let tall = layout(240.0, 4.0 / 3.0);
        assert!(tall.frame_h > landscape.frame_h * 1.6);
        // A portrait photo gives narrow frames, but never slivers.
        let portrait = layout(130.0, 3.0 / 4.0);
        assert!(portrait.frame_w >= 56.0);
        assert!(portrait.frame_w < landscape.frame_w);
        // A panorama is clamped rather than swallowing the strip.
        let pano = layout(130.0, 6.0);
        assert!(pano.frame_w <= 460.0);
        // Below the minimum the numbers stay positive.
        let tiny = layout(40.0, 4.0 / 3.0);
        assert!(tiny.frame_h >= 36.0 && tiny.cell_h >= 60.0);
    }

    /// The marker band's filter tags stay within a few characters.
    #[test]
    fn filter_tags_shorten() {
        assert_eq!(short_filter("Yellow (8)"), "+YEL");
        assert_eq!(short_filter("Orange (21)"), "+ORA");
        assert_eq!(short_filter("Red (25)"), "+RED");
        assert_eq!(short_filter("None"), "+None");
    }

    /// The photo's center crop never stretches.
    #[test]
    fn cover_crop_is_centered() {
        let uv = cover_uv(Vec2::new(560.0, 420.0), 1.0);
        assert!((uv.left() - 0.125).abs() < 1e-4 && (uv.right() - 0.875).abs() < 1e-4);
        let uv = cover_uv(Vec2::new(420.0, 560.0), 4.0 / 3.0);
        assert!(uv.top() > 0.0 && uv.bottom() < 1.0);
    }
}
