//! The window's design language: RAWmakase's own tokens (values from its
//! `ui/design.rs`) so the window reads as part of the app, plus the few
//! things the app itself never needed — the film-back slot's two states,
//! a display size for the film's name, and one accent color per film.

use eframe::egui::{self, Color32, Stroke};

/// RAWmakase's greys and signal colors.
pub(crate) mod tone {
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

/// Type sizes, as the app names them.
pub(crate) mod text {
    pub const MICRO: f32 = 10.0;
    pub const SMALL: f32 = 11.0;
    pub const LABEL: f32 = 12.0;
    pub const BODY: f32 = 13.0;
    pub const TITLE: f32 = 16.0;
}

/// The packaging face: a condensed grotesk for the film badges and the
/// larger film names, bundled with the window (Barlow Semi Condensed,
/// SIL OFL — see licenses/BRAND-ASSETS.md).
pub(crate) fn condensed(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name("hb-condensed".into()))
}

/// The bold cut of [`condensed`].
pub(crate) fn condensed_bold(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name("hb-condensed-bold".into()))
}

/// Registers the bundled faces beside egui's defaults; the default
/// proportional face stays the body text's.
pub(crate) fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "hb-condensed".into(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!(
            "fonts/BarlowSemiCondensed-Medium.ttf"
        ))),
    );
    fonts.font_data.insert(
        "hb-condensed-bold".into(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!(
            "fonts/BarlowSemiCondensed-Bold.ttf"
        ))),
    );
    let fallback = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for name in ["hb-condensed", "hb-condensed-bold"] {
        let mut family = vec![name.to_string()];
        family.extend(fallback.iter().cloned());
        fonts
            .families
            .insert(egui::FontFamily::Name(name.into()), family);
    }
    ctx.set_fonts(fonts);
}

/// Each film's accent: our own reading of the stock's character — the
/// clay of a Portra portrait, Velvia's saturation, silver for the black
/// and white films — not the packaging's colors. All dark enough that
/// `gray(250)` text stays readable on them; the unit test measures it.
pub(crate) fn accent(film_id: &str) -> Color32 {
    match film_id {
        "portra-160" => Color32::from_rgb(146, 94, 80),
        "portra-400" => Color32::from_rgb(154, 100, 58),
        "portra-800" => Color32::from_rgb(152, 84, 52),
        "ektar-100" => Color32::from_rgb(160, 58, 46),
        "gold-200" => Color32::from_rgb(138, 104, 40),
        "pro-400h" => Color32::from_rgb(72, 116, 100),
        "ektachrome-e100" => Color32::from_rgb(58, 100, 146),
        "provia-100f" => Color32::from_rgb(66, 106, 128),
        "velvia-100" => Color32::from_rgb(140, 60, 108),
        "kodachrome-64" => Color32::from_rgb(138, 66, 50),
        "tri-x-400" => Color32::from_rgb(96, 96, 96),
        "hp5-plus" => Color32::from_rgb(104, 99, 92),
        "fp4-plus" => Color32::from_rgb(97, 102, 95),
        "t-max-100" => Color32::from_rgb(90, 99, 108),
        "delta-100" => Color32::from_rgb(96, 97, 100),
        "acros-ii" => Color32::from_rgb(88, 98, 110),
        // A film this window doesn't know (a future bake) gets the app's
        // own accent rather than none.
        _ => tone::ACCENT,
    }
}

/// `a` towards `b`: the slot's red-to-white animation, the curve's blend.
pub(crate) fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        ch(a.r(), b.r()),
        ch(a.g(), b.g()),
        ch(a.b(), b.b()),
        ch(a.a(), b.a()),
    )
}

/// The app's dark visuals, so stock widgets match the drawn ones.
pub(crate) fn apply_theme(ctx: &egui::Context) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(c: Color32) -> f64 {
        let lin = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    }

    /// WCAG contrast between the button text and its fill.
    fn contrast(text: Color32, fill: Color32) -> f64 {
        let (a, b) = (relative_luminance(text), relative_luminance(fill));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Every baked film has its own accent (not the unknown-film
    /// fallback), and the Load button's bright text reads on it at
    /// WCAG AA (4.5:1) or better.
    #[test]
    fn every_film_has_a_readable_accent() {
        let manifest = hb_film::manifest::Manifest::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/film/manifest.json"),
        )
        .expect("baked manifest");
        assert!(!manifest.films.is_empty());
        for film in &manifest.films {
            let fill = accent(&film.id);
            assert_ne!(fill, tone::ACCENT, "{} fell back to the app accent", film.id);
            let ratio = contrast(tone::gray(250), fill);
            assert!(
                ratio >= 4.5,
                "{}: contrast {ratio:.2} under 4.5 on {:?}",
                film.id,
                fill
            );
        }
    }

    /// `mix` hits both ends exactly and the middle linearly.
    #[test]
    fn mix_is_a_lerp() {
        let (a, b) = (Color32::from_rgb(10, 20, 30), Color32::from_rgb(110, 20, 230));
        assert_eq!(mix(a, b, 0.0), a);
        assert_eq!(mix(a, b, 1.0), b);
        assert_eq!(mix(a, b, 0.5), Color32::from_rgb(60, 20, 130));
        // Out-of-range times clamp rather than overshoot.
        assert_eq!(mix(a, b, -1.0), a);
        assert_eq!(mix(a, b, 2.0), b);
    }
}
