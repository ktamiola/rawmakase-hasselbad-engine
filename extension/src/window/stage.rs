//! The stage: the open photo, large, in the selected film.
//!
//! A divider wipes to the rendering without film (drag it from the
//! photo's left edge) — or, with a film pinned (C), to that film, so two
//! stocks face each other on the same photo. Holding Space shows the
//! bare rendering whole, and a film change crossfades between frames.
//! The surround stays neutral grey on purpose: a colored glow would skew
//! how the film's own color reads. Hovering the photo reports the tone
//! under the pointer to the inspector's curve, as scene stops recovered
//! from the base rendering.
//!
//! Strength shows live: the sharp pass renders the exact amount through
//! the app, and until it lands the 560 px film tile is blended over the
//! base at the chosen strength (the same table-toward-identity reading,
//! within a blend's accuracy).

use super::theme::{text, tone};
use super::{spec_key, spec_look, FilmWindow};
use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Key, Pos2, Rect, Sense, Shape, Stroke, StrokeKind,
    TextureId, Vec2,
};
use hb_film::manifest::Manifest;
use std::collections::HashMap;

/// How long a film change takes to crossfade, in seconds.
const CROSSFADE: f64 = 0.18;

/// What the stage keeps between frames.
#[derive(Default)]
pub(super) struct Stage {
    /// The divider: the fraction of the photo, from its left edge, that
    /// shows the compare side. 0 is all film.
    pub(super) wipe: f32,
    /// The spec drawn last frame; a change starts the crossfade.
    shown: Option<String>,
    /// The spec fading out, and when its fade began.
    fading: Option<(String, f64)>,
}

impl Stage {
    /// The state for a new photo: the crossfade belonged to the old one,
    /// the divider stays where the user put it.
    pub(super) fn for_new_photo(&self) -> Self {
        Self {
            wipe: self.wipe,
            ..Self::default()
        }
    }
}

/// Where a pointer at `x` puts the divider inside `rect`: clamped to the
/// photo, never beyond.
fn wipe_fraction(rect: Rect, x: f32) -> f32 {
    if rect.width() <= 0.0 {
        return 0.0;
    }
    ((x - rect.left()) / rect.width()).clamp(0.0, 1.0)
}

/// The scene stops whose print value on `curve` is `print`: where on the
/// curves' x axis a hovered pixel sits. The base curve rises over its
/// plotted range; the first crossing wins, and a value beyond either end
/// clamps to that end.
pub(super) fn stops_for_print(curve: &[[f64; 2]], print: f64) -> Option<f64> {
    if curve.len() < 2 {
        return None;
    }
    if print <= curve[0][1] {
        return Some(curve[0][0]);
    }
    for pair in curve.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if print > a[1] && print <= b[1] && b[1] > a[1] {
            let t = (print - a[1]) / (b[1] - a[1]);
            return Some(a[0] + t * (b[0] - a[0]));
        }
    }
    Some(curve[curve.len() - 1][0])
}

/// One side of the stage: the sharp texture of a spec when it's there,
/// the 560 px look tile until then.
#[derive(Clone, Copy)]
struct SideTex {
    sharp: Option<(TextureId, Vec2)>,
    small: Option<(TextureId, Vec2)>,
}

impl SideTex {
    fn of(textures: &HashMap<String, egui::TextureHandle>, spec: &str) -> Self {
        let tex = |key: &str| textures.get(key).map(|t| (t.id(), t.size_vec2()));
        Self {
            sharp: tex(&format!("large/{spec}")),
            small: tex(spec_look(spec)),
        }
    }
    fn any(&self) -> Option<(TextureId, Vec2)> {
        self.sharp.or(self.small)
    }
}

/// Draws one side into `img`: the sharp render plain (its strength and
/// grain are exact), else the look tile blended over the base at
/// `strength`. `fade` tints the whole side for the crossfade. Returns
/// false when there was nothing to draw.
fn draw_side(
    painter: &egui::Painter,
    img: Rect,
    uv: Rect,
    side: SideTex,
    base_small: Option<TextureId>,
    strength: f32,
    fade: f32,
) -> bool {
    let tint = |a: f32| Color32::WHITE.gamma_multiply(a.clamp(0.0, 1.0));
    if let Some((id, _)) = side.sharp {
        painter.image(id, img, uv, tint(fade));
        return true;
    }
    let Some((id, _)) = side.small else {
        return false;
    };
    match base_small {
        Some(base) if strength < 1.0 => {
            painter.image(base, img, uv, tint(fade));
            painter.image(id, img, uv, tint(fade * strength));
        }
        _ => {
            painter.image(id, img, uv, tint(fade));
        }
    }
    true
}

impl FilmWindow {
    pub(super) fn stage_ui(&mut self, ui: &mut egui::Ui, manifest: &Manifest) {
        let film = self.current_film(manifest).clone();
        let look = self.current_look(manifest);
        let spec = spec_key(&look, self.strength, self.grain);
        let strength = self.strength as f32 / 100.0;
        let full = ui.max_rect();
        ui.allocate_rect(full, Sense::hover());

        let caption_h = 20.0;
        let pad = 14.0;
        let photo_area = Rect::from_min_max(
            full.min + Vec2::splat(pad),
            Pos2::new(full.max.x - pad, full.max.y - caption_h - 10.0),
        );
        let film_side = SideTex::of(&self.textures, &spec);
        let base_side = SideTex::of(&self.textures, &manifest.unload_preset);
        let base_small = base_side.small.map(|(id, _)| id);
        // The pinned film, when it still exists in the manifest.
        let pinned = self.compare.clone().and_then(|c| {
            manifest
                .films
                .iter()
                .find(|f| f.id == c.film_id)
                .map(|f| (f.clone(), spec_key(&c.look, self.strength, self.grain)))
        });
        let pinned_side = pinned
            .as_ref()
            .map(|(_, pspec)| SideTex::of(&self.textures, pspec));

        // The photo's frame, at the tile's aspect.
        let aspect = film_side
            .any()
            .or(base_side.any())
            .map(|(_, s)| s.x / s.y)
            .unwrap_or(4.0 / 3.0);
        let img_size = if photo_area.width() / photo_area.height() > aspect {
            Vec2::new(photo_area.height() * aspect, photo_area.height())
        } else {
            Vec2::new(photo_area.width(), photo_area.width() / aspect)
        };
        let img = Rect::from_center_size(photo_area.center(), img_size.max(Vec2::splat(1.0)));

        // Space shows the photo without film while it's down (unless a
        // control has keyboard focus — Space is its key then).
        let space_held = !ui.ctx().egui_wants_keyboard_input()
            && ui.input(|i| i.key_down(Key::Space))
            && base_side.any().is_some();

        // A setup change starts the crossfade (only between drawable
        // frames: fading from nothing would just flash).
        let now = ui.input(|i| i.time);
        if self.stage.shown.as_deref() != Some(spec.as_str()) {
            if let Some(prev) = self.stage.shown.take() {
                if film_side.any().is_some()
                    && SideTex::of(&self.textures, &prev).any().is_some()
                {
                    self.stage.fading = Some((prev, now));
                }
            }
            self.stage.shown = Some(spec.clone());
        }
        let mut fade_in = 1.0f32;
        let mut fade_under: Option<(SideTex, f32)> = None;
        if let Some((prev, since)) = self.stage.fading.clone() {
            let t = ((now - since) / CROSSFADE) as f32;
            let side = SideTex::of(&self.textures, &prev);
            match side.any() {
                Some(_) if t < 1.0 => {
                    // The previous spec's strength isn't tracked; its
                    // frame fades as it last drew (sharp or full small).
                    fade_under = Some((side, 1.0));
                    fade_in = t.max(0.0);
                    ui.ctx().request_repaint();
                }
                _ => self.stage.fading = None,
            }
        }

        // --- Draw the photo. ---
        let painter = ui.painter();
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let left_side = match (&pinned_side, space_held) {
            (Some(side), false) if side.any().is_some() => Some(*side),
            _ => base_side.any().map(|_| base_side),
        };
        let divider_on =
            !space_held && film_side.any().is_some() && left_side.map_or(false, |s| s.any().is_some());
        if film_side.any().is_none() && base_side.any().is_none() {
            painter.rect_filled(img, 4.0, tone::gray(20));
            let rendering = self.tiles.lock().unwrap().running;
            painter.text(
                img.center(),
                Align2::CENTER_CENTER,
                if rendering { "Rendering…" } else { "No tile" },
                FontId::proportional(text::SMALL),
                tone::gray(125),
            );
        } else if space_held {
            if let Some((id, _)) = base_side.any().or(film_side.any()) {
                painter.image(id, img, uv, Color32::WHITE);
            }
        } else {
            if let Some((side, fade)) = fade_under {
                draw_side(painter, img, uv, side, base_small, 1.0, fade);
            }
            if !draw_side(painter, img, uv, film_side, base_small, strength, fade_in) {
                // No film tile yet: the base stands in rather than a hole.
                if let Some((id, _)) = base_side.any() {
                    painter.image(id, img, uv, Color32::WHITE);
                }
            }
            if divider_on && self.stage.wipe > 0.0 {
                if let Some(side) = left_side {
                    let div_x = img.left() + self.stage.wipe * img.width();
                    let left = Rect::from_min_max(img.min, Pos2::new(div_x, img.max.y));
                    let clipped = painter.with_clip_rect(left);
                    // The pinned side compares at the same strength; the
                    // bare side is always itself.
                    let s = if pinned_side.is_some() { strength } else { 1.0 };
                    draw_side(&clipped, img, uv, side, base_small, s, 1.0);
                }
            }
        }
        painter.rect_stroke(
            img.expand(0.5),
            0.0,
            Stroke::new(1.0, tone::gray(26)),
            StrokeKind::Outside,
        );

        // --- The wipe divider. ---
        let mut dragging = false;
        if divider_on {
            let div_x = img.left() + self.stage.wipe * img.width();
            let grab = Rect::from_center_size(
                Pos2::new(div_x, img.center().y),
                Vec2::new(18.0, img.height()),
            );
            let resp = ui
                .interact(grab, ui.id().with("wipe"), Sense::drag())
                .on_hover_cursor(CursorIcon::ResizeHorizontal);
            dragging = resp.dragged();
            if dragging {
                if let Some(pos) = resp.interact_pointer_pos() {
                    self.stage.wipe = wipe_fraction(img, pos.x);
                }
            }
            let div_x = img.left() + self.stage.wipe * img.width();
            if self.stage.wipe > 0.005 {
                painter.vline(
                    div_x + 1.0,
                    img.y_range(),
                    Stroke::new(1.0, Color32::from_black_alpha(110)),
                );
                painter.vline(div_x, img.y_range(), Stroke::new(1.0, tone::gray(236)));
            }
            // The handle: a round tab near the photo's lower edge.
            let handle = Pos2::new(
                div_x.clamp(img.left() + 10.0, img.right() - 10.0),
                img.bottom() - 22.0,
            );
            let hovered = resp.hovered() || dragging;
            painter.circle_filled(
                handle,
                9.0,
                if hovered {
                    tone::gray(250)
                } else {
                    tone::gray(236).gamma_multiply(0.92)
                },
            );
            for dir in [-1.0f32, 1.0] {
                painter.add(Shape::convex_polygon(
                    vec![
                        Pos2::new(handle.x + dir * 2.0, handle.y - 3.0),
                        Pos2::new(handle.x + dir * 5.0, handle.y),
                        Pos2::new(handle.x + dir * 2.0, handle.y + 3.0),
                    ],
                    tone::gray(22),
                    Stroke::NONE,
                ));
            }
            // What each side is, while the wipe shows both.
            if self.stage.wipe > 0.005 || dragging {
                let left_label = match &pinned {
                    Some((pfilm, _)) => pfilm.name.to_uppercase(),
                    None => "WITHOUT FILM".into(),
                };
                if div_x - img.left() > 92.0 {
                    chip(painter, img.min + Vec2::splat(8.0), &left_label);
                }
                if img.right() - div_x > 92.0 {
                    chip_right(
                        painter,
                        Pos2::new(img.right() - 8.0, img.top() + 8.0),
                        &right_label(&film.name, self.strength),
                    );
                }
            }
        }
        if space_held {
            chip(painter, img.min + Vec2::splat(8.0), "WITHOUT FILM");
            ui.ctx().request_repaint();
        }

        // --- The tone under the pointer, for the inspector's curve. ---
        self.hover_stops = None;
        if !dragging && !space_held {
            if let Some(pos) = ui.ctx().pointer_latest_pos() {
                if img.contains(pos) {
                    if let Some(map) = &self.base_luma {
                        let u = (pos.x - img.left()) / img.width();
                        let v = (pos.y - img.top()) / img.height();
                        let print = map.sample(u, v);
                        self.hover_stops =
                            stops_for_print(&manifest.base_tone, print as f64).map(|s| s as f32);
                    }
                }
            }
        }

        // --- The caption line. ---
        let cap_y = full.max.y - caption_h / 2.0 - 4.0;
        let name = painter.text(
            Pos2::new(img.left(), cap_y),
            Align2::LEFT_CENTER,
            if space_held {
                "WITHOUT FILM".to_string()
            } else {
                right_label(&film.name, self.strength)
            },
            FontId::proportional(text::SMALL),
            tone::gray(200),
        );
        let honest = painter.text(
            Pos2::new(name.right() + 8.0, cap_y),
            Align2::LEFT_CENTER,
            "Your photo with its current edit, plus this film.",
            FontId::proportional(text::MICRO),
            tone::gray(125),
        );
        // The hint, in whatever length still fits beside the caption.
        let hint_font = FontId::proportional(text::MICRO);
        let long_hint = match &pinned {
            Some((pfilm, _)) => format!(
                "SPACE — WITHOUT FILM · WIPE COMPARES {} · C — UNPIN",
                pfilm.name.to_uppercase()
            ),
            None => {
                "HOLD SPACE — WITHOUT FILM · DRAG FROM THE LEFT EDGE TO COMPARE · C — PIN THIS FILM"
                    .to_string()
            }
        };
        for hint in [
            long_hint.as_str(),
            "SPACE — WITHOUT FILM · DRAG TO COMPARE · C — PIN",
            "SPACE · DRAG · C",
        ] {
            let width = painter
                .layout_no_wrap(hint.into(), hint_font.clone(), tone::gray(110))
                .size()
                .x;
            if img.right() - width > honest.right() + 24.0 {
                painter.text(
                    Pos2::new(img.right(), cap_y),
                    Align2::RIGHT_CENTER,
                    hint,
                    hint_font,
                    tone::gray(110),
                );
                break;
            }
        }
    }
}

/// The stage's name for the film side: the film, with its strength when
/// it isn't the full look.
fn right_label(name: &str, strength: u32) -> String {
    if strength == 100 {
        name.to_uppercase()
    } else {
        format!("{} · {strength}%", name.to_uppercase())
    }
}

/// A small label plate over the photo.
fn chip(painter: &egui::Painter, min: Pos2, label: &str) {
    let galley = painter.layout_no_wrap(
        label.to_string(),
        FontId::proportional(text::MICRO),
        tone::gray(225),
    );
    let rect = Rect::from_min_size(min, galley.size() + Vec2::new(10.0, 6.0));
    painter.rect_filled(rect, 3.0, Color32::from_black_alpha(150));
    painter.galley(min + Vec2::new(5.0, 3.0), galley, tone::gray(225));
}

/// [`chip`], laid out from its top-right corner.
fn chip_right(painter: &egui::Painter, top_right: Pos2, label: &str) {
    let galley = painter.layout_no_wrap(
        label.to_string(),
        FontId::proportional(text::MICRO),
        tone::gray(225),
    );
    let size = galley.size() + Vec2::new(10.0, 6.0);
    let min = Pos2::new(top_right.x - size.x, top_right.y);
    let rect = Rect::from_min_size(min, size);
    painter.rect_filled(rect, 3.0, Color32::from_black_alpha(150));
    painter.galley(min + Vec2::new(5.0, 3.0), galley, tone::gray(225));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The divider follows the pointer and never leaves the photo.
    #[test]
    fn wipe_stays_inside_the_photo() {
        let rect = Rect::from_min_max(Pos2::new(100.0, 0.0), Pos2::new(300.0, 150.0));
        assert_eq!(wipe_fraction(rect, 100.0), 0.0);
        assert_eq!(wipe_fraction(rect, 200.0), 0.5);
        assert_eq!(wipe_fraction(rect, 300.0), 1.0);
        // Beyond either edge clamps.
        assert_eq!(wipe_fraction(rect, -50.0), 0.0);
        assert_eq!(wipe_fraction(rect, 1000.0), 1.0);
        // A degenerate rect stays put instead of dividing by zero.
        let empty = Rect::from_min_max(Pos2::ZERO, Pos2::new(0.0, 10.0));
        assert_eq!(wipe_fraction(empty, 5.0), 0.0);
    }

    /// Print values map back to the stops that produced them, and values
    /// beyond the curve clamp to its ends.
    #[test]
    fn hover_print_maps_to_scene_stops() {
        let near = |got: Option<f64>, want: f64| {
            let got = got.expect("a position on the curve");
            assert!((got - want).abs() < 1e-9, "got {got}, wanted {want}");
        };
        let curve = [[-6.0, 0.0], [0.0, 0.5], [2.0, 1.0]];
        near(stops_for_print(&curve, 0.25), -3.0);
        near(stops_for_print(&curve, 0.75), 1.0);
        near(stops_for_print(&curve, 0.0), -6.0);
        near(stops_for_print(&curve, -0.2), -6.0);
        near(stops_for_print(&curve, 1.4), 2.0);
        // A flat shoulder is skipped, not divided by.
        let plateau = [[-2.0, 0.4], [0.0, 0.8], [1.0, 0.8], [2.0, 0.9]];
        near(stops_for_print(&plateau, 0.6), -1.0);
        near(stops_for_print(&plateau, 0.85), 1.5);
        // Too short to mean anything.
        assert_eq!(stops_for_print(&[[0.0, 0.5]], 0.5), None);
    }

    /// The film-side caption carries the strength only when reduced.
    #[test]
    fn stage_labels_say_the_strength() {
        assert_eq!(right_label("Portra 400", 100), "PORTRA 400");
        assert_eq!(right_label("Portra 400", 50), "PORTRA 400 · 50%");
    }
}
