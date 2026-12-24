//! `hb film`: bake the film looks and presets, check them against the
//! simulation, the model and the installed app, and install them.

use crate::imgio;
use crate::Args;
use anyhow::{bail, Context, Result};
use hb_color::{de, space};
use hb_film::films::{BwFilter, Film, Kind};
use hb_film::grain::{self, Format};
use hb_film::{bake, cube::Cube, preset, probe};
use std::path::{Path, PathBuf};

const APP_DEFAULT: &str = "/Applications/RAWmakase.app/Contents/MacOS/rawmakase";

pub fn film(a: &Args) -> Result<()> {
    match a.positional.first().map(String::as_str) {
        Some("bake") => bake_cmd(a),
        Some("check") => check_cmd(a),
        Some("install") => install_cmd(a),
        _ => bail!(
            "film bake [--films a,b] [--out assets/film] [--venv tools/film-bake/.venv] [--n 33]\n\
             film check [--films a,b] [--assets assets/film] --out DIR [--app BIN]\n\
             film install [--assets assets/film] [--data-dir DIR] [--app BIN]"
        ),
    }
}

fn chosen(a: &Args) -> Result<Vec<Film>> {
    let films = hb_film::films::all()?;
    Ok(match a.value("films") {
        Some(list) => {
            let ids: Vec<&str> = list.split(',').map(str::trim).collect();
            for id in &ids {
                if !films.iter().any(|f| f.id == *id) {
                    bail!("no film {id}");
                }
            }
            films
                .into_iter()
                .filter(|f| ids.contains(&f.id.as_str()))
                .collect()
        }
        None => films,
    })
}

/// A film's looks: the base one, plus the filter variants for B&W.
fn looks_of(film: &Film) -> Vec<(BwFilter, String)> {
    match film.kind {
        Kind::Bw => BwFilter::ALL
            .iter()
            .map(|f| (*f, format!("{}{}", film.look_name(), f.suffix())))
            .collect(),
        _ => vec![(BwFilter::None, film.look_name())],
    }
}

fn grain_label(film: &Film) -> (String, bool) {
    match &film.grain {
        Some(g) if g.label.is_some() => (g.label.clone().unwrap(), true),
        Some(g) if g.scale == "rms" => (format!("RMS {}", g.value), false),
        Some(g) if g.scale == "pgi-6x6-8x10" => (format!("PGI {} (6x6 at 8x10)", g.value), true),
        _ => ("not published".into(), true),
    }
}

fn bake_cmd(a: &Args) -> Result<()> {
    let films = chosen(a)?;
    let out = PathBuf::from(a.value("out").unwrap_or("assets/film"));
    let venv = PathBuf::from(a.value("venv").unwrap_or("tools/film-bake/.venv"));
    let n: usize = a.value("n").unwrap_or("33").parse()?;
    let looks_dir = out.join("looks").join(preset::GROUP);
    let presets_dir = out.join("presets");
    let reference_dir = out.join("reference");
    for d in [&looks_dir, &presets_dir, &reference_dir] {
        std::fs::create_dir_all(d)?;
    }
    let ctx = bake::Bake::new(&venv, &out.join(".work"));
    let patches = probe::patches();

    let mut manifest_films = Vec::new();
    for f in &films {
        let t0 = std::time::Instant::now();
        let g6 = grain::calibrate(f, Format::Square6x6);
        let g35 = grain::calibrate(f, Format::F35mm);
        let mut look_entries = Vec::new();
        let mut tone = Vec::new();
        match f.kind {
            Kind::Bw => {
                let weights = ctx.bw_weights(f.bw.as_ref().context("bw data")?)?;
                for (i, (filter, look)) in looks_of(f).iter().enumerate() {
                    let cube = bake::bw_cube(f, *filter, weights[i], n)?;
                    if *filter == BwFilter::None {
                        tone = bake::tone_response(&cube);
                    }
                    std::fs::write(looks_dir.join(format!("{look}.cube")), cube.write())?;
                    std::fs::write(
                        presets_dir.join(format!("{look}.xmp")),
                        preset::film_preset(look, &g6),
                    )?;
                    // The reference the check compares the app against:
                    // the model's print of each probe patch, rendered
                    // through the base curve as the cube renders it,
                    // stored as display-linear values.
                    let model = hb_film::bw::BwModel::new(f.bw.as_ref().unwrap(), weights[i]);
                    let reference: Vec<[f64; 3]> = patches
                        .iter()
                        .map(|p| {
                            let print = model.tone(model.luminance(*p));
                            hb_film::tone::scene_to_display([print, print, print])
                                .map(space::srgb_decode)
                        })
                        .collect();
                    write_reference(&reference_dir, look, &reference, weights[i])?;
                    look_entries.push((filter.title().to_string(), look.clone()));
                }
            }
            _ => {
                let cube = ctx
                    .color_cube(f, n)
                    .with_context(|| format!("baking {}", f.id))?;
                tone = bake::tone_response(&cube);
                let look = f.look_name();
                std::fs::write(looks_dir.join(format!("{look}.cube")), cube.write())?;
                std::fs::write(
                    presets_dir.join(format!("{look}.xmp")),
                    preset::film_preset(&look, &g6),
                )?;
                let prints = ctx.simulate(f.spektra.as_ref().unwrap(), &patches)?;
                let reference: Vec<[f64; 3]> = prints
                    .iter()
                    .map(|p| hb_film::tone::scene_to_display(*p).map(space::srgb_decode))
                    .collect();
                write_reference(&reference_dir, &look, &reference, [0.0; 3])?;
                look_entries.push(("None".into(), look));
            }
        }
        // Grain presets for the format switch.
        std::fs::write(
            presets_dir.join(format!("{} · Grain 6x6.xmp", f.name)),
            preset::grain_preset(&format!("{} · Grain 6x6", f.name), &g6),
        )?;
        std::fs::write(
            presets_dir.join(format!("{} · Grain 35mm.xmp", f.name)),
            preset::grain_preset(&format!("{} · Grain 35mm", f.name), &g35),
        )?;
        let (grain_text, grain_approx) = grain_label(f);
        manifest_films.push(hb_film::manifest::ManifestFilm {
            id: f.id.clone(),
            name: f.name.clone(),
            maker: f.maker.clone(),
            kind: match f.kind {
                Kind::ColorNegative => "color-negative",
                Kind::Slide => "slide",
                Kind::Bw => "bw",
            }
            .into(),
            iso: f.iso,
            process: f.process.clone(),
            introduced: f.introduced,
            availability: f.availability.clone(),
            grain_label: grain_text,
            grain_approximate: grain_approx,
            resolving_power: f.resolving_power.clone(),
            character: f.character.clone(),
            source: f.source.clone(),
            source_url: f.source_url.clone(),
            color_credit: f.kind != Kind::Bw,
            looks: look_entries
                .iter()
                .map(|(filter, look)| hb_film::manifest::LookEntry {
                    filter: filter.clone(),
                    look: look.clone(),
                })
                .collect(),
            grain: hb_film::manifest::FilmGrain {
                g6x6: g6.into(),
                g35: g35.into(),
            },
            tone,
        });
        println!(
            "baked {} in {:.1} s (grain 6x6 amount {} size {})",
            f.id,
            t0.elapsed().as_secs_f64(),
            g6.amount,
            g6.size
        );
    }

    // The unload pieces, the shared grain-off preset and the licence note.
    std::fs::write(
        looks_dir.join(format!("{}.cube", preset::NO_FILM)),
        bake::no_film_cube(n).write(),
    )?;
    std::fs::write(
        presets_dir.join(format!("{}.xmp", preset::NO_FILM)),
        preset::unload_preset(),
    )?;
    std::fs::write(
        presets_dir.join("Grain Off.xmp"),
        preset::grain_preset("Grain Off", &grain::OFF),
    )?;
    std::fs::write(out.join("LICENSES.md"), LICENSES)?;
    hb_film::manifest::Manifest {
        group: preset::GROUP.into(),
        unload_preset: preset::NO_FILM.into(),
        base_tone: bake::base_response(),
        films: manifest_films,
    }
    .save(&out.join("manifest.json"))?;
    let _ = std::fs::remove_dir_all(out.join(".work"));
    println!("baked {} films into {}", films.len(), out.display());
    Ok(())
}

fn write_reference(dir: &Path, look: &str, linear: &[[f64; 3]], weights: [f64; 3]) -> Result<()> {
    std::fs::write(
        dir.join(format!("{look}.json")),
        serde_json::to_vec(&serde_json::json!({
            "look": look,
            "weights": weights,
            "linear": linear,
        }))?,
    )?;
    Ok(())
}

/// ΔE00 statistics between two linear sRGB patch lists.
fn de_stats(a: &[[f64; 3]], b: &[[f64; 3]]) -> (f64, f64, f64) {
    let lab = |p: &[f64; 3]| {
        space::xyz_to_lab(
            &hb_color::mat3::mul_vec(&space::XYZ_D65_FROM_SRGB, p),
            &space::WP_D65,
        )
    };
    let mut des: Vec<f64> = a
        .iter()
        .zip(b)
        .map(|(x, y)| de::ciede2000(&lab(x), &lab(y)))
        .collect();
    des.sort_by(f64::total_cmp);
    let n = des.len();
    let mean = des.iter().sum::<f64>() / n as f64;
    (mean, des[((n - 1) as f64 * 0.95) as usize], des[n - 1])
}

fn check_cmd(a: &Args) -> Result<()> {
    let films = chosen(a)?;
    let assets = PathBuf::from(a.value("assets").unwrap_or("assets/film"));
    let out = PathBuf::from(a.value("out").context("--out is required")?);
    std::fs::create_dir_all(&out)?;
    let app = a
        .value("app")
        .map(str::to_string)
        .unwrap_or_else(|| APP_DEFAULT.into());
    if !Path::new(&app).exists() {
        bail!("RAWmakase not found at {app}");
    }

    // The probe chart, its flat sidecar, and the baseline render.
    let patches = probe::patches();
    let chart = probe::chart(&patches);
    let dng_path = out.join("probe.dng");
    std::fs::write(&dng_path, probe::dng(&chart))?;
    let flat = out.join("flat.xmp");
    std::fs::write(&flat, crate::harness::FLAT_XMP)?;
    let render = |xmp: Option<&Path>, name: &str| -> Result<Vec<[f64; 3]>> {
        let tif = out.join(format!("{name}.tiff"));
        let mut cmd = std::process::Command::new(&app);
        cmd.args([
            "render",
            dng_path.to_str().unwrap(),
            tif.to_str().unwrap(),
            "--sidecar",
            flat.to_str().unwrap(),
            "--overwrite",
        ]);
        if let Some(xmp) = xmp {
            cmd.args(["--xmp", xmp.to_str().unwrap()]);
        }
        let status = cmd
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .status()?;
        if !status.success() {
            bail!("rawmakase render failed for {name}");
        }
        let img = imgio::load_linear(&tif)?;
        probe::read(&img, patches.len())
    };

    let mut report = String::from("# Film checks\n\n");

    // 1. The display model: the app's flat render against our prediction.
    let base = render(None, "baseline")?;
    let predicted: Vec<[f64; 3]> = patches
        .iter()
        .map(|p| hb_film::tone::scene_to_display(*p).map(space::srgb_decode))
        .collect();
    let (m, p95, max) = de_stats(&base, &predicted);
    report += &format!(
        "Display model (app flat render vs scene_to_display): mean ΔE00 {m:.2}, p95 {p95:.2}, max {max:.2}\n\n"
    );
    report += "| look | mean ΔE00 | p95 | max | Δmid grey (stops) | kink (8-bit) | note |\n|---|---|---|---|---|---|---|\n";

    // The grey-ramp patches bracketing scene mid grey, for the brightness
    // gate: a film must not shift the photo's exposure.
    let mid_delta = |rendered: &[[f64; 3]]| -> f64 {
        let lum = |p: &[f64; 3]| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
        let mut delta = 0.0;
        for i in [15usize, 16] {
            delta += (lum(&rendered[i]) / lum(&base[i]).max(1e-9)).log2();
        }
        delta / 2.0
    };

    // 2. Each look through the app against its reference.
    let mut failures = Vec::new();
    for f in &films {
        for (_, look) in looks_of(f) {
            let cube_path = assets
                .join("looks")
                .join(preset::GROUP)
                .join(format!("{look}.cube"));
            let cube = Cube::read(&std::fs::read_to_string(&cube_path)?)
                .with_context(|| cube_path.display().to_string())?;
            let kink = bake::banding_kink(&cube);
            let reference_path = assets.join("reference").join(format!("{look}.json"));
            let reference: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&reference_path)?)?;
            let reference: Vec<[f64; 3]> = serde_json::from_value(reference["linear"].clone())?;
            // Predicted app output without needing the look installed:
            // the look's cube applied to the measured flat render.
            let xmp = out.join(format!("measure-{look}.xmp"));
            std::fs::write(&xmp, preset::measure_xmp(&look))?;
            let rendered = render(Some(&xmp), &format!("render-{look}"))?;
            let (m, p95, max) = de_stats(&rendered, &reference);
            let dmid = mid_delta(&rendered);
            let (target_mean, target_p95, target_mid) = (1.5, 4.0, 0.15);
            let pass =
                m <= target_mean && p95 <= target_p95 && kink <= 2.0 && dmid.abs() <= target_mid;
            if !pass {
                failures.push(look.clone());
            }
            report += &format!(
                "| {look} | {m:.2} | {p95:.2} | {max:.2} | {dmid:+.3} | {kink:.2} | {} |\n",
                if pass { "pass" } else { "FAIL" }
            );
        }
        // Grain: the rounded settings against the published figure.
        let (rms, approx) = grain::rms_target(f);
        let g6 = grain::calibrate(f, Format::Square6x6);
        let achieved = grain::achieved_rms(&g6, Format::Square6x6);
        report += &format!(
            "| {} grain | target rms {rms:.1}{} | achieved {achieved:.1} | {} | | | {} |\n",
            f.name,
            if approx { " (approx)" } else { "" },
            if g6.amount >= 100.0 { "clamped" } else { "" },
            if approx || (achieved / rms - 1.0).abs() <= 0.15 {
                "pass"
            } else {
                "FAIL"
            }
        );
    }
    println!("{report}");
    std::fs::write(out.join("film-check.md"), &report)?;
    if !failures.is_empty() {
        bail!("checks failed for: {}", failures.join(", "));
    }
    Ok(())
}

fn install_cmd(a: &Args) -> Result<()> {
    let assets = PathBuf::from(a.value("assets").unwrap_or("assets/film"));
    let app = a
        .value("app")
        .map(str::to_string)
        .unwrap_or_else(|| APP_DEFAULT.into());
    let data = a
        .value("data-dir")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("RAWMAKASE_DATA_DIR")
                .map(PathBuf::from)
                .or_else(|| dirs_home().map(|h| h.join("Library/Application Support/RAWmakase")))
        })
        .context("no data dir; pass --data-dir")?;

    // Presets into the user library.
    let presets_src = assets.join("presets");
    let presets_dst = data.join("xmp-presets").join(preset::GROUP);
    std::fs::create_dir_all(&presets_dst)?;
    let mut copied = 0;
    for entry in std::fs::read_dir(&presets_src)? {
        let entry = entry?;
        if entry.path().extension().and_then(|e| e.to_str()) == Some("xmp") {
            std::fs::copy(entry.path(), presets_dst.join(entry.file_name()))?;
            copied += 1;
        }
    }

    // Looks through the app's own validated importer; a previous
    // install's files go first, or changed cubes would import renamed.
    let replaced = preset::remove_installed_looks(&data, preset::GROUP)?;
    let looks = assets.join("looks").join(preset::GROUP);
    let status = std::process::Command::new(&app)
        .arg("import-profiles")
        .arg(&looks)
        .status()
        .with_context(|| format!("running {app}"))?;
    if !status.success() {
        bail!("rawmakase import-profiles failed");
    }
    println!(
        "{copied} presets into {}; looks imported{}. Restart RAWmakase to see them.",
        presets_dst.display(),
        if replaced > 0 {
            format!(" ({replaced} replaced)")
        } else {
            String::new()
        }
    );
    Ok(())
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

const LICENSES: &str = r#"# Licenses of the generated film assets

- The color looks (`looks/HB Film (simulated)/*.cube` for the color
  negative and slide films) are derivatives of the spektrafilm film
  profiles by Andrea Volpato
  (https://github.com/andreavolpato/spektrafilm), licensed CC BY-SA 4.0.
  Each cube carries the credit in its header and notes the modification
  (composition with the inverse of the DNG default tone curve). These
  cubes stay CC BY-SA 4.0.
- The black and white looks are modelled by this repository from the
  manufacturers' published datasheets and are MIT like the rest of the
  code. They are simulations, not measured film.
- The presets (`presets/*.xmp`) are MIT.
- spektrafilm itself is GPL-3.0 and runs only as a separate program during
  baking; nothing of it is linked into or shipped with the extension.
"#;
