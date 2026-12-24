//! The film list: identity, datasheet facts for the window, and the model
//! inputs (spektrafilm stock names for color, digitised curves for black
//! and white, grain figures for the calibration).
//!
//! Everything here is sourced; a figure a maker does not publish is an
//! empty string or `None` and the window says "not published". Digitised
//! curves are coarse readings of the published plots and are labelled
//! approximate wherever they are shown.

use anyhow::{Context, Result};
use serde::Deserialize;

/// What a film is, for grouping and for the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    ColorNegative,
    Slide,
    Bw,
}

impl Kind {
    pub fn group_title(self) -> &'static str {
        match self {
            Kind::ColorNegative => "Color negative",
            Kind::Slide => "Slide",
            Kind::Bw => "Black and white",
        }
    }
}

/// How the maker states grain, so the window can label the scale.
#[derive(Clone, Debug, Deserialize)]
pub struct Grain {
    /// `rms` (diffuse RMS granularity), `pgi-6x6-8x10` (Kodak Print Grain
    /// Index for a 6x6 negative at 8x10), `rms-fuji-color` (Fujifilm's
    /// color-negative RMS, shown but never used for calibration), or empty
    /// when nothing is published.
    pub scale: String,
    pub value: f64,
    /// A display override ("PGI under 25…", "not published (estimated…)").
    #[serde(default)]
    pub label: Option<String>,
    /// The RMS-equivalent the calibration uses when `scale` is not a
    /// usable RMS: this project's documented estimate, named in `label`.
    #[serde(default)]
    pub calibration_rms: Option<f64>,
}

/// The spektrafilm stocks a color film renders through.
#[derive(Clone, Debug, Deserialize)]
pub struct Spektra {
    pub film: String,
    /// The print paper; `None` scans the film itself (slides).
    #[serde(default)]
    pub print: Option<String>,
}

/// The black and white model's datasheet inputs.
#[derive(Clone, Debug, Deserialize)]
pub struct Bw {
    /// What light the spectral sensitivity was measured against:
    /// `equal-energy` (Kodak), `tungsten-2850` (Ilford wedge spectrograms)
    /// or `daylight-5400` (Fujifilm).
    pub measured_under: String,
    /// Whether `sensitivity` values are `log` (log10 relative) or `linear`.
    pub scale: String,
    /// `[nm, value]` points digitised from the published spectrogram.
    pub sensitivity: Vec<[f64; 2]>,
    /// `[relative log exposure, density]` points digitised from the
    /// published characteristic curve, base and fog included.
    pub curve: Vec<[f64; 2]>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Film {
    /// File- and id-safe slug.
    pub id: String,
    pub name: String,
    pub maker: String,
    pub kind: Kind,
    pub iso: u32,
    pub process: String,
    /// The year this formulation was introduced.
    pub introduced: u32,
    pub availability: String,
    #[serde(default)]
    pub grain: Option<Grain>,
    /// "60 / 200 lines/mm (1.6:1 / 1000:1)" or empty when not published.
    #[serde(default)]
    pub resolving_power: String,
    /// A sentence or two for the window.
    pub character: String,
    pub source: String,
    pub source_url: String,
    #[serde(default)]
    pub spektra: Option<Spektra>,
    #[serde(default)]
    pub bw: Option<Bw>,
    /// Visible grain clump scale on the negative, micrometres: an estimate
    /// used only to pick the grain Size control; labelled approximate.
    pub grain_um: f64,
}

impl Film {
    /// The look and preset name in RAWmakase.
    pub fn look_name(&self) -> String {
        self.name.clone()
    }
}

#[derive(Deserialize)]
struct FileFormat {
    film: Vec<Film>,
}

/// Every film, in the order the window lists them.
pub fn all() -> Result<Vec<Film>> {
    let text = include_str!("../data/films.toml");
    let parsed: FileFormat = toml::from_str(text).context("data/films.toml")?;
    Ok(parsed.film)
}

/// The B&W contrast filters offered for every black and white film:
/// Wratten numbers, with approximate 50% transmission cut-ons. A filter
/// variant's look is "<film> +<suffix>".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BwFilter {
    None,
    Yellow,
    Orange,
    Red,
}

impl BwFilter {
    pub const ALL: [Self; 4] = [Self::None, Self::Yellow, Self::Orange, Self::Red];

    /// The long-pass cut-on wavelength (50% transmission), nm. These are
    /// the classic Wratten 8 / 21 / 25 contrast filters, modelled as
    /// smooth long-pass edges; the exact published curves vary by a few
    /// nanometres between editions.
    pub fn cut_on_nm(self) -> Option<f64> {
        match self {
            Self::None => None,
            Self::Yellow => Some(465.0),
            Self::Orange => Some(550.0),
            Self::Red => Some(600.0),
        }
    }

    pub fn suffix(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Yellow => " +Yellow",
            Self::Orange => " +Orange",
            Self::Red => " +Red",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Yellow => "Yellow (8)",
            Self::Orange => "Orange (21)",
            Self::Red => "Red (25)",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn films_parse_and_have_their_model_inputs() {
        let films = all().unwrap();
        assert!(films.len() >= 2);
        for f in &films {
            assert!(!f.id.is_empty() && !f.name.is_empty());
            assert!(
                f.id.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{} is not a slug",
                f.id
            );
            match f.kind {
                Kind::Bw => {
                    let bw = f.bw.as_ref().expect("a B&W film carries its model");
                    assert!(bw.sensitivity.len() >= 5, "{}", f.id);
                    assert!(bw.curve.len() >= 5, "{}", f.id);
                    // The curve must rise.
                    let d0 = bw.curve.first().unwrap()[1];
                    let d1 = bw.curve.last().unwrap()[1];
                    assert!(d1 > d0 + 0.8, "{} curve barely rises", f.id);
                }
                _ => {
                    assert!(f.spektra.is_some(), "{} names no spektrafilm stock", f.id);
                }
            }
            assert!(f.grain_um > 3.0 && f.grain_um < 40.0);
        }
        // Ids are unique.
        let mut ids: Vec<&str> = films.iter().map(|f| f.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), films.len());
    }
}
