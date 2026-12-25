//! Baking the looks: the color films through spektrafilm (a separate
//! Python process in `tools/film-bake`, GPL, never linked), the black and
//! white films through [`crate::bw`].
//!
//! Every cube is the same sandwich: the input is corrected back to the
//! scene ([`crate::tone::display_to_scene`], undoing the base profile's
//! ACR3 rendering so film contrast is not stacked on the app's), the film
//! and print are simulated on the scene, and the print is shown at the
//! brightness of the base rendering.
//!
//! How that last step works depends on what the print already is:
//!
//! - **Color** prints and slides carry a full display contrast of their
//!   own (film gamma times paper gamma). They are shown as they are,
//!   relative to paper white, with the exposure chosen so mid grey lands
//!   where the base puts it ([`Anchor`]). Rendering them through ACR3 as
//!   well would apply a second contrast curve: mid grey holds, and
//!   everything under it sinks by up to two stops.
//! - **Black and white** prints are modelled at an overall gamma of 1.05,
//!   so they are still scene-proportional and do go through the base
//!   curve ([`crate::tone::scene_to_display`]).

use crate::bw::BwModel;
use crate::cube::Cube;
use crate::films::{Bw, BwFilter, Film, Spektra};
use crate::tone;
use anyhow::{bail, ensure, Context, Result};
use std::path::PathBuf;
use std::process::Command;

/// Encoded source white sits 2.47 stops over mid grey in the film's frame
/// (0.18 · 2^2.47 ≈ 1.0): the anchoring RAWmakase's own spektrafilm recipe
/// uses, which keeps mid grey at mid grey.
pub const STOPS_ABOVE_MIDGRAY: f64 = 2.47;

/// How far a color film's mean exposure over the working tones may sit
/// from the base rendering, in stops ([`exposure_shift`]). Velvia, the
/// contrastiest slide, needs about half a stop.
pub const MAX_EXPOSURE_SHIFT: f64 = 0.6;

/// Credit lines every color cube carries, as the spektrafilm profile
/// license (CC BY-SA 4.0) requires of derivatives.
pub fn color_credit() -> Vec<String> {
    vec![
        "Baked from spektrafilm film profiles by Andrea Volpato".into(),
        "https://github.com/andreavolpato/spektrafilm".into(),
        "Profiles and derived LUTs: CC BY-SA 4.0; modified by hb-film".into(),
        "(composed with the inverse of the DNG default tone curve).".into(),
        "A datasheet-driven simulation, not measured film.".into(),
    ]
}

pub fn bw_credit(film: &Film) -> Vec<String> {
    vec![
        format!("Modelled by hb-film from {}", film.source),
        "A datasheet-driven simulation, not measured film.".into(),
    ]
}

/// How a color film's print is brought to the base rendering's brightness.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    /// Scene exposure ahead of the film, in stops.
    pub push: f64,
    /// The print's paper white (linear luminance), shown as display white.
    pub white: f64,
}

impl Anchor {
    /// The grey ramp an anchor is solved on: scene stops around mid grey,
    /// far enough up to reach paper white.
    pub fn ramp() -> Vec<f64> {
        (-80..=60).map(|i| i as f64 / 10.0).collect()
    }

    /// Solves the anchor from the print luminance of each [`Self::ramp`]
    /// step: the push at which mid grey, relative to paper white, prints
    /// where the base rendering shows it.
    pub fn solve(stops: &[f64], print: &[f64]) -> Result<Self> {
        ensure!(stops.len() == print.len(), "one print value per ramp step");
        let white = print.iter().copied().fold(0.0, f64::max);
        ensure!(white > 0.0, "the print is black");
        let target = crate::acr3::at(0.18) * white;
        for i in 1..print.len() {
            let (a, b) = (print[i - 1], print[i]);
            if a < target && b >= target {
                let t = (target - a) / (b - a);
                return Ok(Self {
                    push: stops[i - 1] + t * (stops[i] - stops[i - 1]),
                    white,
                });
            }
        }
        bail!("the print never reaches the base rendering's mid grey")
    }

    /// A print value as display-linear light.
    fn show(&self, print: [f64; 3]) -> [f64; 3] {
        print.map(|v| (v / self.white).clamp(0.0, 1.0))
    }
}

fn luminance(p: [f64; 3]) -> f64 {
    0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]
}

/// The Python side: a pinned spektrafilm in its own environment.
pub struct Bake {
    pub python: PathBuf,
    pub runner: PathBuf,
    pub work: PathBuf,
}

impl Bake {
    pub fn new(venv_dir: &std::path::Path, work: &std::path::Path) -> Self {
        Self {
            python: venv_dir.join("bin/python"),
            runner: venv_dir
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .join("bake_runner.py"),
            work: work.to_path_buf(),
        }
    }

    fn run_job(&self, job: serde_json::Value) -> Result<serde_json::Value> {
        std::fs::create_dir_all(&self.work)?;
        let job_path = self.work.join("job.json");
        std::fs::write(&job_path, serde_json::to_vec_pretty(&job)?)?;
        let out = Command::new(&self.python)
            .arg(&self.runner)
            .arg(&job_path)
            .output()
            .with_context(|| format!("running {}", self.python.display()))?;
        if !out.status.success() {
            bail!(
                "bake_runner failed:\n{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text
            .lines()
            .rev()
            .find(|l| l.starts_with('{'))
            .unwrap_or("{}");
        Ok(serde_json::from_str(line).unwrap_or(serde_json::json!({})))
    }

    /// Scene-linear sRGB values through the film simulation; returns
    /// linear sRGB prints/scans, gamut-compressed into 0..1.
    pub fn simulate(&self, spektra: &Spektra, scenes: &[[f64; 3]]) -> Result<Vec<[f64; 3]>> {
        std::fs::create_dir_all(&self.work)?;
        let input = self.work.join("in.f32");
        let output = self.work.join("out.f32");
        let mut bytes = Vec::with_capacity(scenes.len() * 12);
        for s in scenes {
            for c in s {
                bytes.extend_from_slice(&(*c as f32).to_le_bytes());
            }
        }
        std::fs::write(&input, &bytes)?;
        let gain = 0.18 * 2f64.powf(STOPS_ABOVE_MIDGRAY);
        self.run_job(serde_json::json!({
            "kind": "simulate",
            "film": spektra.film,
            "print": spektra.print,
            "scan_film": spektra.print.is_none(),
            "gain": gain,
            "input": input,
            "output": output,
            "count": scenes.len(),
        }))?;
        let raw = std::fs::read(&output)?;
        ensure!(raw.len() == scenes.len() * 12, "short simulation output");
        let mut out = Vec::with_capacity(scenes.len());
        for i in 0..scenes.len() {
            let mut px = [0f64; 3];
            for (c, v) in px.iter_mut().enumerate() {
                let o = (i * 3 + c) * 4;
                *v = f32::from_le_bytes(raw[o..o + 4].try_into().unwrap()) as f64;
            }
            out.push(px);
        }
        Ok(out)
    }

    /// The anchor for a film and paper, solved on a simulated grey ramp.
    pub fn anchor(&self, spektra: &Spektra) -> Result<Anchor> {
        let stops = Anchor::ramp();
        let greys: Vec<[f64; 3]> = stops.iter().map(|s| [0.18 * 2f64.powf(*s); 3]).collect();
        let prints = self.simulate(spektra, &greys)?;
        let lum: Vec<f64> = prints.into_iter().map(luminance).collect();
        Anchor::solve(&stops, &lum)
    }

    /// Scene-linear sRGB values as the film's look shows them, in
    /// display-linear sRGB.
    pub fn render(
        &self,
        spektra: &Spektra,
        anchor: &Anchor,
        scenes: &[[f64; 3]],
    ) -> Result<Vec<[f64; 3]>> {
        let gain = 2f64.powf(anchor.push);
        let pushed: Vec<[f64; 3]> = scenes.iter().map(|s| s.map(|v| v * gain)).collect();
        let prints = self.simulate(spektra, &pushed)?;
        Ok(prints.into_iter().map(|p| anchor.show(p)).collect())
    }

    /// The spectral channel mix for a B&W film, one weight triple per
    /// filter, through the Mallett 2019 sRGB basis under D65.
    pub fn bw_weights(&self, bw: &Bw) -> Result<[[f64; 3]; 4]> {
        let reply = self.run_job(serde_json::json!({
            "kind": "bw_weights",
            "measured_under": bw.measured_under,
            "scale": bw.scale,
            "sensitivity": bw.sensitivity,
            "cut_ons": BwFilter::ALL.iter().map(|f| f.cut_on_nm()).collect::<Vec<_>>(),
        }))?;
        let w = reply
            .get("weights")
            .and_then(|v| v.as_array())
            .context("bake_runner returned no weights")?;
        ensure!(w.len() == 4, "four filter variants");
        let mut out = [[0f64; 3]; 4];
        for (i, triple) in w.iter().enumerate() {
            let t = triple.as_array().context("a weight triple")?;
            for c in 0..3 {
                out[i][c] = t[c].as_f64().context("a weight")?;
            }
        }
        Ok(out)
    }

    /// A color film's cube: every node corrected back to the scene, then
    /// rendered on the film at its anchor.
    pub fn color_cube(&self, film: &Film, anchor: &Anchor, n: usize) -> Result<Cube> {
        let spektra = film.spektra.as_ref().context("a color film")?;
        let mut nodes = Vec::with_capacity(n * n * n);
        let step = 1.0 / (n - 1) as f64;
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    nodes.push(tone::display_to_scene([
                        r as f64 * step,
                        g as f64 * step,
                        b as f64 * step,
                    ]));
                }
            }
        }
        let out = self.render(spektra, anchor, &nodes)?;
        let mut cube = Cube::new(n, &film.look_name());
        for (i, px) in out.iter().enumerate() {
            cube.data[i] = px.map(|v| hb_color::space::srgb_encode(v) as f32);
        }
        cube.comments = color_credit();
        cube.comments.push(format!("Film data: {}", spektra.film));
        Ok(cube)
    }
}

/// A black and white film's cube for one filter: pure Rust, no Python.
pub fn bw_cube(film: &Film, filter: BwFilter, weights: [f64; 3], n: usize) -> Result<Cube> {
    let bw = film.bw.as_ref().context("a B&W film")?;
    let model = BwModel::new(bw, weights);
    let mut cube = Cube::fill(
        n,
        &format!("{}{}", film.look_name(), filter.suffix()),
        |node| {
            let scene = tone::display_to_scene(node);
            let print = model.tone(model.luminance(scene));
            // The print, rendered as the app renders any photo.
            tone::scene_to_display([print, print, print])
        },
    );
    cube.comments = bw_credit(film);
    cube.comments.push(format!(
        "Channel mix r {:.3} g {:.3} b {:.3} ({})",
        model.weights[0],
        model.weights[1],
        model.weights[2],
        filter.title()
    ));
    Ok(cube)
}

/// The identity look that unloads a film.
pub fn no_film_cube(n: usize) -> Cube {
    let mut cube = Cube::identity(n, crate::preset::NO_FILM);
    cube.comments = vec![
        "The identity look: renders exactly as the base profile.".into(),
        "Applying it takes a loaded film off the photo.".into(),
    ];
    cube
}

/// The look's tone response for the window's curve: output encoded
/// luminance over scene stops around mid grey, through the same
/// display-side path the app uses.
pub fn tone_response(cube: &Cube) -> Vec<[f64; 2]> {
    (-24..=10)
        .map(|i| {
            let stops = i as f64 / 4.0;
            let scene = 0.18 * 2f64.powf(stops);
            let display = tone::scene_to_display([scene; 3]);
            let out = cube.sample(display);
            // Encoded luminance of the output.
            let lum = 0.2126 * hb_color::space::srgb_decode(out[0])
                + 0.7152 * hb_color::space::srgb_decode(out[1])
                + 0.0722 * hb_color::space::srgb_decode(out[2]);
            [stops, hb_color::space::srgb_encode(lum)]
        })
        .collect()
}

/// The base rendering's own response on the same axis (the identity
/// look): the reference line under every film's curve, and what a film's
/// brightness is measured against.
pub fn base_response() -> Vec<[f64; 2]> {
    (-24..=10)
        .map(|i| {
            let stops = i as f64 / 4.0;
            let scene = 0.18 * 2f64.powf(stops);
            [stops, tone::scene_to_display([scene; 3])[1]]
        })
        .collect()
}

/// A film's exposure against the base rendering over the tones photos are
/// made of: the mean difference in stops of display light from 3 stops
/// under mid grey to 2 over. Mid grey alone is not enough — a second
/// contrast curve leaves it in place and sinks everything below it.
pub fn exposure_shift(tone: &[[f64; 2]], base: &[[f64; 2]]) -> f64 {
    let light = |v: f64| hb_color::space::srgb_decode(v).max(1e-6);
    let deltas: Vec<f64> = tone
        .iter()
        .zip(base)
        .filter(|(t, _)| (-3.0..=2.0).contains(&t[0]))
        .map(|(t, b)| (light(t[1]) / light(b[1])).log2())
        .collect();
    deltas.iter().sum::<f64>() / deltas.len().max(1) as f64
}

/// A cube's smoothness gate, the banding idea from `hb-color::look`
/// adapted to RGB tables: the largest second difference the cube adds to
/// smooth ramps over the identity's own curvature, in 8-bit steps.
/// Visible bands need more than about 1.5; film curves are smooth, so a
/// kink means a bad bake.
pub fn banding_kink(cube: &Cube) -> f64 {
    let ramps: Vec<Box<dyn Fn(f64) -> [f64; 3]>> = vec![
        Box::new(|t| [t, t, t]),
        Box::new(|t| [0.55 + 0.25 * t, 0.62, 0.78 - 0.18 * t]),
        Box::new(|t| [0.5, 0.5 - 0.35 * t, 0.5 - 0.45 * t]),
        Box::new(|t| {
            let h = t * std::f64::consts::TAU * 0.9;
            [
                0.5 + 0.2 * h.cos(),
                0.5 + 0.2 * (h - 2.094).cos(),
                0.5 + 0.2 * (h + 2.094).cos(),
            ]
        }),
    ];
    let steps = 1024;
    let mut kink = 0f64;
    for ramp in &ramps {
        let out: Vec<[f64; 3]> = (0..steps)
            .map(|i| {
                cube.sample(ramp(i as f64 / (steps - 1) as f64))
                    .map(|v| v * 255.0)
            })
            .collect();
        let base: Vec<[f64; 3]> = (0..steps)
            .map(|i| ramp(i as f64 / (steps - 1) as f64).map(|v| v * 255.0))
            .collect();
        for c in 0..3 {
            for i in 1..steps - 1 {
                let d2 = (out[i + 1][c] - 2.0 * out[i][c] + out[i - 1][c]).abs();
                let d2_base = (base[i + 1][c] - 2.0 * base[i][c] + base[i - 1][c]).abs();
                kink = kink.max(d2 - d2_base);
            }
        }
    }
    kink
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::films;

    #[test]
    fn bw_cube_is_grey_monotone_and_smooth() {
        let films = films::all().unwrap();
        let trix = films.iter().find(|f| f.id == "tri-x-400").unwrap();
        let cube = bw_cube(trix, BwFilter::None, [0.3, 0.5, 0.2], 33).unwrap();
        // Grey in, grey out, rising along the grey axis.
        let mut last = -1.0;
        for i in 0..=64 {
            let t = i as f64 / 64.0;
            let out = cube.sample([t, t, t]);
            assert!((out[0] - out[1]).abs() < 1e-6 && (out[1] - out[2]).abs() < 1e-6);
            assert!(out[0] >= last - 1e-6, "not monotone at {t}");
            last = out[0];
        }
        let kink = banding_kink(&cube);
        assert!(kink < 2.0, "kink {kink}");
    }

    /// The brightness property the presets must keep: a film's rendering
    /// of scene mid grey lands where the base rendering puts mid grey, so
    /// loading a film never shifts the photo's exposure.
    #[test]
    fn mid_grey_stays_where_the_base_puts_it() {
        let films = films::all().unwrap();
        let trix = films.iter().find(|f| f.id == "tri-x-400").unwrap();
        let cube = bw_cube(trix, BwFilter::None, [0.3, 0.5, 0.2], 33).unwrap();
        let display_mid = crate::tone::scene_to_display([0.18; 3]);
        let out = cube.sample(display_mid);
        assert!(
            (out[1] - display_mid[1]).abs() < 0.02,
            "film mid grey {} vs base {}",
            out[1],
            display_mid[1]
        );
    }

    /// An anchored print puts mid grey where the base does and paper white
    /// at display white.
    #[test]
    fn the_anchor_places_mid_grey_and_white() {
        let stops = Anchor::ramp();
        // A stand-in print: an S-curve topping out at 0.7.
        let print = |s: f64| 0.7 / (1.0 + (-(s + 0.3) * 1.1).exp());
        let lum: Vec<f64> = stops.iter().map(|s| print(*s)).collect();
        let a = Anchor::solve(&stops, &lum).unwrap();
        let mid = a.show([print(a.push); 3])[1];
        assert!((mid - crate::acr3::at(0.18)).abs() < 2e-3, "{mid}");
        assert!((a.show([a.white; 3])[1] - 1.0).abs() < 1e-9);
    }

    /// The shipped color looks keep the photo's exposure across its tones,
    /// not only at mid grey.
    #[test]
    fn shipped_color_films_keep_the_exposure() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/film/manifest.json"
        );
        let m = crate::manifest::Manifest::load(std::path::Path::new(path)).unwrap();
        for f in m.films.iter().filter(|f| f.kind != "bw") {
            let mean = exposure_shift(&f.tone, &m.base_tone);
            assert!(mean.abs() <= MAX_EXPOSURE_SHIFT, "{}: {mean:+.2}", f.id);
        }
    }

    #[test]
    fn identity_cube_has_no_kink() {
        let cube = no_film_cube(33);
        assert!(banding_kink(&cube) < 0.2);
    }
}
