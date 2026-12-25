//! The film badge: a box-end label drawn for each film — the maker's
//! band with its mark, the film's name in the packaging face, the big
//! ISO, and the film's accent as the bottom strip. An original design
//! in the spirit of the boxes, not a copy of any of them.

use super::logos::{Logos, Maker};
use super::theme::{self, text, tone};
use eframe::egui::{self, Align2, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use hb_film::manifest::ManifestFilm;

/// A maker's band: its background and the color its mark and lettering
/// take on it.
pub(crate) fn band_colors(maker: Option<Maker>) -> (Color32, Color32) {
    match maker {
        // Kodak yellow; the mark itself stays red.
        Some(Maker::Kodak) => (Color32::from_rgb(243, 208, 10), Color32::from_rgb(40, 30, 0)),
        // Fujifilm green, white lettering.
        Some(Maker::Fujifilm) => (Color32::from_rgb(0, 102, 58), Color32::from_gray(245)),
        // Ilford's black-and-white packaging.
        Some(Maker::Ilford) => (Color32::from_gray(12), Color32::from_gray(235)),
        _ => (tone::gray(43), tone::gray(225)),
    }
}

/// The badge's height for a given width (the proportions of a 120 box
/// end, clamped so narrow panes keep a readable badge).
pub(crate) fn height_for(width: f32) -> f32 {
    (width * 0.30).clamp(76.0, 96.0)
}

/// Draws the film's badge filling `width`, and returns its response
/// (the inspector uses hover for nothing yet; the contact sheet clicks).
pub(crate) fn badge(
    ui: &mut egui::Ui,
    logos: &mut Logos,
    film: &ManifestFilm,
    accent: Color32,
    width: f32,
) -> egui::Response {
    let height = height_for(width);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    draw(ui, logos, film, accent, rect);
    response
}

/// Draws the badge into `rect` (the contact sheet draws its own cells).
pub(crate) fn draw(
    ui: &egui::Ui,
    logos: &mut Logos,
    film: &ManifestFilm,
    accent: Color32,
    rect: Rect,
) {
    let ctx = ui.ctx();
    let painter = ui.painter();
    let maker = Maker::of(&film.maker);
    let (band, band_ink) = band_colors(maker);
    let radius = 5.0;

    // The card and its maker band.
    painter.rect_filled(rect, radius, tone::gray(30));
    let band_h = (rect.height() * 0.30).clamp(20.0, 26.0);
    let band_rect = Rect::from_min_max(rect.min, Pos2::new(rect.max.x, rect.top() + band_h));
    painter.rect_filled(
        band_rect,
        CornerRadius {
            nw: radius as u8,
            ne: radius as u8,
            sw: 0,
            se: 0,
        },
        band,
    );
    // The maker's mark, left in the band; the process, right.
    let mark_h = band_h * 0.52;
    let drawn = logos.draw(
        ctx,
        painter,
        maker.unwrap_or(Maker::Kodak),
        Pos2::new(rect.left() + 10.0, band_rect.center().y),
        mark_h,
        band_ink,
    );
    if maker.is_none() || drawn.is_none() {
        painter.text(
            Pos2::new(rect.left() + 10.0, band_rect.center().y),
            Align2::LEFT_CENTER,
            film.maker.to_uppercase(),
            theme::condensed_bold(mark_h * 1.2),
            band_ink,
        );
    }
    painter.text(
        Pos2::new(rect.right() - 10.0, band_rect.center().y),
        Align2::RIGHT_CENTER,
        &film.process,
        theme::condensed_bold(text::SMALL),
        band_ink.gamma_multiply(0.85),
    );

    // The body: name left, the ISO block right.
    let body = Rect::from_min_max(
        Pos2::new(rect.left(), band_rect.bottom()),
        Pos2::new(rect.right(), rect.bottom() - 5.0),
    );
    let iso_font = theme::condensed_bold((body.height() * 0.46).clamp(18.0, 26.0));
    let iso_galley = painter.layout_no_wrap(film.iso.to_string(), iso_font.clone(), tone::gray(236));
    let iso_left = body.right() - 10.0 - iso_galley.size().x;
    painter.text(
        Pos2::new(body.right() - 10.0, body.top() + body.height() * 0.30),
        Align2::RIGHT_CENTER,
        "ISO",
        theme::condensed(text::MICRO),
        tone::gray(140),
    );
    painter.text(
        Pos2::new(body.right() - 10.0, body.bottom() - body.height() * 0.30),
        Align2::RIGHT_CENTER,
        film.iso.to_string(),
        iso_font,
        tone::gray(236),
    );

    // The name scales down rather than running under the ISO.
    let name = film.name.to_uppercase();
    let name_room = iso_left - 12.0 - (body.left() + 10.0);
    let mut name_size = (body.height() * 0.42).clamp(17.0, 24.0);
    while name_size > 12.0 {
        let w = painter
            .layout_no_wrap(name.clone(), theme::condensed_bold(name_size), tone::gray(236))
            .size()
            .x;
        if w <= name_room {
            break;
        }
        name_size -= 1.0;
    }
    painter.text(
        Pos2::new(body.left() + 10.0, body.top() + body.height() * 0.34),
        Align2::LEFT_CENTER,
        &name,
        theme::condensed_bold(name_size),
        tone::gray(240),
    );
    let subtitle = format!("{} · 120", film.kind_title().to_uppercase());
    painter.text(
        Pos2::new(body.left() + 10.0, body.bottom() - body.height() * 0.26),
        Align2::LEFT_CENTER,
        subtitle,
        theme::condensed(text::MICRO),
        tone::gray(150),
    );

    // The film's accent as the bottom strip, and the card's edge.
    painter.rect_filled(
        Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - 5.0), rect.max),
        CornerRadius {
            nw: 0,
            ne: 0,
            sw: radius as u8,
            se: radius as u8,
        },
        accent,
    );
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, tone::gray(52)),
        StrokeKind::Inside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every maker band keeps its mark and lettering readable: WCAG-ish
    /// contrast between band and ink of at least 3:1 (large text).
    #[test]
    fn maker_bands_stay_readable() {
        let lum = |c: Color32| {
            let lin = |v: u8| {
                let v = v as f64 / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
        };
        for maker in [Maker::Kodak, Maker::Fujifilm, Maker::Ilford, Maker::Hasselblad] {
            let (band, ink) = band_colors(Some(maker));
            let (a, b) = (lum(band), lum(ink));
            let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(contrast >= 3.0, "{maker:?}: contrast {contrast:.2}");
        }
    }

    /// The badge keeps box-end proportions across pane widths.
    #[test]
    fn badge_height_tracks_width_within_bounds() {
        assert_eq!(height_for(100.0), 76.0);
        assert_eq!(height_for(300.0), 90.0);
        assert_eq!(height_for(400.0), 96.0);
    }
}
