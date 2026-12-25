//! The baked assets' manifest: everything the Film Magazine window shows
//! and applies, written by `hb film bake`, read beside the cubes and
//! presets.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GrainJson {
    pub amount: f64,
    pub size: f64,
    pub roughness: f64,
}

impl From<crate::grain::GrainSettings> for GrainJson {
    fn from(g: crate::grain::GrainSettings) -> Self {
        Self {
            amount: g.amount,
            size: g.size,
            roughness: g.roughness,
        }
    }
}

impl From<&GrainJson> for crate::grain::GrainSettings {
    fn from(g: &GrainJson) -> Self {
        Self {
            amount: g.amount,
            size: g.size,
            roughness: g.roughness,
        }
    }
}

/// One selectable look of a film: the base one, or a B&W filter variant.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LookEntry {
    /// "None", "Yellow (8)", "Orange (21)", "Red (25)".
    pub filter: String,
    /// The look and preset name.
    pub look: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FilmGrain {
    pub g6x6: GrainJson,
    pub g35: GrainJson,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManifestFilm {
    pub id: String,
    pub name: String,
    pub maker: String,
    /// "color-negative", "slide" or "bw".
    pub kind: String,
    pub iso: u32,
    pub process: String,
    pub introduced: u32,
    pub availability: String,
    pub grain_label: String,
    pub grain_approximate: bool,
    pub resolving_power: String,
    pub character: String,
    pub source: String,
    pub source_url: String,
    /// Whether the look derives from spektrafilm (carries the CC BY-SA
    /// credit).
    pub color_credit: bool,
    pub looks: Vec<LookEntry>,
    pub grain: FilmGrain,
    /// The base look's tone response: [scene stops from mid grey, encoded
    /// output luminance].
    pub tone: Vec<[f64; 2]>,
}

impl ManifestFilm {
    pub fn discontinued(&self) -> bool {
        self.availability
            .to_ascii_lowercase()
            .contains("discontinued")
    }
    pub fn kind_title(&self) -> &'static str {
        match self.kind.as_str() {
            "color-negative" => "Color negative",
            "slide" => "Slide",
            _ => "Black and white",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub group: String,
    pub unload_preset: String,
    /// The strength presets' group ("look at 25/50/75%"); empty in
    /// manifests baked before strengths shipped.
    #[serde(default)]
    pub strength_group: String,
    /// The strengths shipped as presets, in percent, besides 100.
    #[serde(default)]
    pub strengths: Vec<u32>,
    /// The base rendering's tone response on the films' axis: the
    /// reference line the window draws under every film's curve.
    #[serde(default)]
    pub base_tone: Vec<[f64; 2]>,
    pub films: Vec<ManifestFilm>,
}

impl Manifest {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| path.display().to_string())?;
        serde_json::from_slice(&bytes).with_context(|| path.display().to_string())
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        std::fs::write(path, serde_json::to_vec_pretty(self)?)
            .with_context(|| path.display().to_string())
    }
}
