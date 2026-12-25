//! The window's remembered choices: strip height, view, browse filter,
//! strength, grain and favorites, in a small JSON file under the
//! extension's data folder. Written when something changes, read once
//! at startup; a missing or unreadable file is the defaults.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Prefs {
    pub strip_height: f32,
    /// "stage" or "contact".
    pub view: String,
    /// "all", "color", "slide", "bw" or "fav".
    pub browse: String,
    /// 25, 50, 75 or 100.
    pub strength: u32,
    /// "6x6", "35" or "off".
    pub grain: String,
    pub favorites: Vec<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            strip_height: 0.0, // 0: follow the window until the user drags.
            view: "stage".into(),
            browse: "all".into(),
            strength: 100,
            grain: "6x6".into(),
            favorites: Vec::new(),
        }
    }
}

pub(crate) fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("extension-data/dev.tamiola.hasselblad-engine/film-window.json")
}

pub(crate) fn load(path: &Path) -> Prefs {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub(crate) fn save(path: &Path, prefs: &Prefs) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(prefs) {
        let _ = std::fs::write(path, bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prefs round-trip, and garbage reads as the defaults.
    #[test]
    fn prefs_round_trip_and_tolerate_garbage() {
        let dir = std::env::temp_dir().join(format!("hb-film-prefs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = path(&dir);
        assert_eq!(load(&file), Prefs::default());
        let mut p = Prefs::default();
        p.strip_height = 180.0;
        p.view = "contact".into();
        p.favorites = vec!["portra-400".into()];
        save(&file, &p);
        assert_eq!(load(&file), p);
        std::fs::write(&file, b"not json").unwrap();
        assert_eq!(load(&file), Prefs::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
