//! The maker logos: Kodak, Fujifilm, Ilford and Hasselblad, as vector
//! marks rasterized sharp for whatever size and display the window runs
//! on. The SVGs are the wordmarks from Wikimedia Commons (listed there
//! as public domain — simple shapes below the threshold of originality;
//! they remain trademarks of their owners, see licenses/BRAND-ASSETS.md).
//!
//! Monochrome marks (Fujifilm's lettering, Ilford, Hasselblad) are
//! recolored to white when loaded and tinted at draw time, so one
//! texture serves dim frame marks and bright inspector headers alike.
//! Kodak's mark keeps its red and is drawn as it is.

use eframe::egui::{self, Color32, Pos2, Rect, TextureId, Vec2};
use std::collections::HashMap;

/// A maker with a bundled mark.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Maker {
    Kodak,
    Fujifilm,
    Ilford,
    Hasselblad,
}

impl Maker {
    /// The maker as the manifest names it.
    pub(crate) fn of(name: &str) -> Option<Self> {
        match name {
            "Kodak" => Some(Self::Kodak),
            "Fujifilm" => Some(Self::Fujifilm),
            "Ilford" => Some(Self::Ilford),
            "Hasselblad" => Some(Self::Hasselblad),
            _ => None,
        }
    }

    /// The SVG source, and the fill of its lettering to recolor to
    /// white (`None` keeps the mark's own colors).
    fn source(self) -> (&'static str, Option<&'static str>) {
        match self {
            // Red K-and-wordmark; stays as printed.
            Self::Kodak => (include_str!("logos/kodak.svg"), None),
            // Black lettering with the red dash: the lettering goes
            // white, the dash stays red.
            Self::Fujifilm => (include_str!("logos/fujifilm.svg"), Some("#000000")),
            Self::Ilford => (include_str!("logos/ilford.svg"), Some("#000000")),
            Self::Hasselblad => (include_str!("logos/hasselblad.svg"), Some("rgb(55,53,53)")),
        }
    }

    /// Whether the rasterized mark is white-on-transparent, i.e. meant
    /// to be tinted at draw time.
    pub(crate) fn mono(self) -> bool {
        !matches!(self, Self::Kodak)
    }
}

/// The rasterized marks, cached per maker and pixel height.
#[derive(Default)]
pub(crate) struct Logos {
    cache: HashMap<(Maker, u32), Option<(egui::TextureHandle, f32)>>,
}

impl Logos {
    /// The maker's mark at `height` points: its texture and logical
    /// size. `None` when the SVG failed to parse (never expected; the
    /// sources are bundled and covered by a test).
    pub(crate) fn mark(
        &mut self,
        ctx: &egui::Context,
        maker: Maker,
        height: f32,
    ) -> Option<(TextureId, Vec2)> {
        let ppp = ctx.pixels_per_point();
        let px = (height * ppp).round().max(2.0) as u32;
        let entry = self
            .cache
            .entry((maker, px))
            .or_insert_with(|| {
                rasterize(maker, px).map(|(image, aspect)| {
                    let name = format!("logo/{maker:?}/{px}");
                    (
                        ctx.load_texture(name, image, egui::TextureOptions::LINEAR),
                        aspect,
                    )
                })
            })
            .as_ref()?;
        let size = Vec2::new(height * entry.1, height);
        Some((entry.0.id(), size))
    }

    /// Draws the mark left-aligned and vertically centered at `left`,
    /// `height` points tall, in `tint` (monochrome marks take it as
    /// their color; Kodak's keeps its colors and takes only the alpha).
    /// Returns the drawn rect.
    pub(crate) fn draw(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        maker: Maker,
        left: Pos2,
        height: f32,
        tint: Color32,
    ) -> Option<Rect> {
        let (id, size) = self.mark(ctx, maker, height)?;
        let tint = if maker.mono() {
            tint
        } else {
            Color32::WHITE.gamma_multiply(tint.a() as f32 / 255.0)
        };
        let rect = Rect::from_min_size(Pos2::new(left.x, left.y - size.y / 2.0), size);
        painter.image(
            id,
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            tint,
        );
        Some(rect)
    }
}

/// Rasterizes a maker's SVG at `px` height; gives the image and its
/// width-to-height ratio.
fn rasterize(maker: Maker, px: u32) -> Option<(egui::ColorImage, f32)> {
    let (svg, recolor) = maker.source();
    let svg = match recolor {
        Some(from) => svg
            .replace(&format!("fill:{from}"), "fill:#ffffff")
            .replace(&format!("fill=\"{from}\""), "fill=\"#ffffff\""),
        None => svg.to_string(),
    };
    let tree = resvg::usvg::Tree::from_data(svg.as_bytes(), &resvg::usvg::Options::default()).ok()?;
    let size = tree.size();
    if size.height() <= 0.0 || size.width() <= 0.0 {
        return None;
    }
    let aspect = size.width() / size.height();
    let scale = px as f32 / size.height();
    let w = (size.width() * scale).ceil().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, px)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let mut image = egui::ColorImage::new(
        [pixmap.width() as usize, pixmap.height() as usize],
        vec![Color32::TRANSPARENT; (pixmap.width() * pixmap.height()) as usize],
    );
    for (dst, src) in image.pixels.iter_mut().zip(pixmap.pixels()) {
        let c = src.demultiply();
        *dst = Color32::from_rgba_unmultiplied(c.red(), c.green(), c.blue(), c.alpha());
    }
    Some((image, aspect))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every bundled mark parses and rasterizes with visible pixels, and
    /// the monochrome ones really came out white (tintable).
    #[test]
    fn every_mark_rasterizes() {
        for maker in [
            Maker::Kodak,
            Maker::Fujifilm,
            Maker::Ilford,
            Maker::Hasselblad,
        ] {
            let (image, aspect) = rasterize(maker, 48).expect("rasterizes");
            assert!(aspect > 0.5, "{maker:?} aspect {aspect}");
            let visible = image.pixels.iter().filter(|p| p.a() > 10).count();
            assert!(
                visible > 100,
                "{maker:?} drew only {visible} visible pixels"
            );
            if maker.mono() {
                let colored = image
                    .pixels
                    .iter()
                    .filter(|p| {
                        p.a() > 128 && (p.r() < 240 || p.g() < 240 || p.b() < 240)
                    })
                    .count();
                // Fujifilm keeps its red dash; the lettering dominates.
                assert!(
                    (colored as f64) < visible as f64 * 0.2,
                    "{maker:?}: {colored} of {visible} opaque pixels are not white"
                );
            }
        }
    }

    /// The manifest's makers all map to a mark.
    #[test]
    fn every_manifest_maker_has_a_mark() {
        let manifest = hb_film::manifest::Manifest::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/film/manifest.json"),
        )
        .expect("baked manifest");
        for film in &manifest.films {
            assert!(
                Maker::of(&film.maker).is_some(),
                "{} has no mark for {}",
                film.id,
                film.maker
            );
        }
    }
}
