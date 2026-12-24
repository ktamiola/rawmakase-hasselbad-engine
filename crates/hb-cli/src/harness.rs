//! The evaluation harness: known-truth demosaic scoring from real files
//! (`truth`), synthetic targets with exact ground truth (`synth`), probe
//! DNGs rendered through the installed RAWmakase for app-side scoring
//! (`appcheck`), render comparison (`compare-tiff`), known-truth highlight
//! reconstruction (`clipcheck`), timings (`bench`) and GPU parity
//! (`parity`).

use crate::imgio;
use crate::Args;
use anyhow::{bail, Context, Result};
use hb_color::metrics::{self, Rgb};
use hb_engine::demosaic::{self, Algo};
use hb_engine::noise::NoiseModel;
use hb_engine::{falsecolor, CfaPattern, Mosaic, RgbImage};
use std::path::{Path, PathBuf};

pub const FLAT_XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    crs:ProcessVersion="11.0"
    crs:WhiteBalance="As Shot"
    crs:Exposure2012="0.00" crs:Contrast2012="0" crs:Highlights2012="0"
    crs:Shadows2012="0" crs:Whites2012="0" crs:Blacks2012="0"
    crs:Texture="0" crs:Clarity2012="0" crs:Dehaze="0"
    crs:Vibrance="0" crs:Saturation="0"
    crs:Sharpness="0" crs:SharpenRadius="+1.0" crs:SharpenDetail="25" crs:SharpenEdgeMasking="0"
    crs:LuminanceSmoothing="0" crs:ColorNoiseReduction="0"
    crs:ToneCurveName2012="Linear"
    crs:ConvertToGrayscale="False">
   <crs:ToneCurvePV2012><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:ToneCurvePV2012>
   <crs:ToneCurvePV2012Red><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:ToneCurvePV2012Red>
   <crs:ToneCurvePV2012Green><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:ToneCurvePV2012Green>
   <crs:ToneCurvePV2012Blue><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:ToneCurvePV2012Blue>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;

fn algos_from(a: &Args) -> Vec<Algo> {
    match a.value("algos") {
        Some(list) => list
            .split(',')
            .filter_map(|s| Algo::parse(s.trim()))
            .collect(),
        None => Algo::ALL.to_vec(),
    }
}

struct Scores {
    algo: &'static str,
    noise_tag: String,
    psnr: f64,
    de_mean: f64,
    de_p95: f64,
    false_color: f64,
    zipper: f64,
    ms: f64,
}

fn score_table(rows: &[Scores]) -> String {
    let mut s = String::from(
        "| algo | noise | PSNR dB | ΔE00 mean | ΔE00 p95 | false color | zipper | ms |\n|---|---|---|---|---|---|---|---|\n",
    );
    for r in rows {
        s += &format!(
            "| {} | {} | {:.2} | {:.3} | {:.3} | {:.4} | {:.4} | {:.0} |\n",
            r.algo, r.noise_tag, r.psnr, r.de_mean, r.de_p95, r.false_color, r.zipper, r.ms
        );
    }
    s
}

/// Deterministic Gaussian-ish noise (sum of three uniforms).
struct Rng(u64);
impl Rng {
    fn next_f64(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as f64 / (1u64 << 31) as f64 - 1.0
    }
    /// Three uniforms on ±1 sum to unit variance.
    fn gauss(&mut self) -> f64 {
        self.next_f64() + self.next_f64() + self.next_f64()
    }
}

/// Builds a half-size ground truth from a real file (balanced domain) and
/// the matching probe mosaic. Returns (truth, probe cfa).
fn make_truth(raw: &hb_engine::raw::RawImage, noise: &NoiseModel) -> (RgbImage, CfaPattern) {
    let balanced = hb_engine::raw::balance(raw);
    let m = Mosaic {
        data: &balanced,
        width: raw.width,
        height: raw.height,
        cfa: raw.cfa,
    };
    // The truth maker: LMMSE plus suppression, then a 2×2 box; box
    // averaging cancels the Nyquist-rate false color any demosaic leaves,
    // and the synthetic suite (exact truth) guards against shared bias.
    let mut full = demosaic::run(Algo::Lmmse, &m, noise);
    falsecolor::suppress(&mut full, noise, 1.0);
    let [l, t, w, h] = raw.visible;
    let (w2, h2) = (w / 2 & !1, h / 2 & !1);
    let mut truth = RgbImage::new(w2, h2);
    for y in 0..h2 {
        for x in 0..w2 {
            let mut acc = [0f32; 3];
            for dy in 0..2 {
                for dx in 0..2 {
                    let p = full.at(l + x * 2 + dx, t + y * 2 + dy);
                    for c in 0..3 {
                        acc[c] += p[c] * 0.25;
                    }
                }
            }
            truth.data[y * w2 + x] = acc;
        }
    }
    let cfa = CfaPattern::new(raw.cfa.pattern_at(l, t), 0, 0);
    (truth, cfa)
}

fn mosaic_of(truth: &RgbImage, cfa: CfaPattern) -> Vec<f32> {
    let (w, h) = (truth.width, truth.height);
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            out[y * w + x] = truth.at(x, y)[cfa.color(x, y)];
        }
    }
    out
}

/// Scores every algorithm against a truth image over its probe mosaic.
#[allow(clippy::too_many_arguments)]
fn score_algos(
    truth: &RgbImage,
    probe: &[f32],
    cfa: CfaPattern,
    algos: &[Algo],
    noise: &NoiseModel,
    cam_to_xyz: &hb_color::mat3::Mat3,
    noise_tag: &str,
    suppress: f32,
    out: &mut Vec<Scores>,
    renders: &mut Vec<(String, RgbImage)>,
) {
    let (w, h) = (truth.width, truth.height);
    let m = Mosaic {
        data: probe,
        width: w,
        height: h,
        cfa,
    };
    let t_ref = Rgb::new(truth.flat(), w, h);
    for algo in algos {
        let t0 = std::time::Instant::now();
        let mut img = demosaic::run(*algo, &m, noise);
        falsecolor::suppress(&mut img, noise, suppress);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let r = Rgb::new(img.flat(), w, h);
        let de = metrics::de_stats(r, t_ref, cam_to_xyz, 8);
        let (fc, _share) = metrics::false_color(t_ref, r, 8);
        out.push(Scores {
            algo: algo.name(),
            noise_tag: noise_tag.into(),
            psnr: metrics::psnr(r, t_ref, 1.0),
            de_mean: de.mean,
            de_p95: de.p95,
            false_color: fc,
            zipper: metrics::zipper(t_ref, r, 8),
            ms,
        });
        renders.push((format!("{}-{}", algo.name(), noise_tag), img));
    }
}

/// Picks interesting crop origins from the truth image: the busiest block
/// (most high-frequency energy) and the most colorful block.
fn pick_crops(truth: &RgbImage, size: usize) -> Vec<(String, usize, usize)> {
    let (w, h) = (truth.width, truth.height);
    let mut best_hf = (0.0f32, 0usize, 0usize);
    let mut best_chroma = (0.0f32, 0usize, 0usize);
    let step = size / 2;
    for by in (8..h.saturating_sub(size + 8)).step_by(step.max(1)) {
        for bx in (8..w.saturating_sub(size + 8)).step_by(step.max(1)) {
            let mut hf = 0.0;
            let mut chroma = 0.0;
            for y in (by..by + size).step_by(2) {
                for x in (bx..bx + size).step_by(2) {
                    let p = truth.at(x, y);
                    let q = truth.at(x + 1, y);
                    let l1 = (p[0] + p[1] + p[2]) / 3.0;
                    let l2 = (q[0] + q[1] + q[2]) / 3.0;
                    hf += (l1 - l2).abs();
                    chroma += (p[0] - p[1]).abs() + (p[2] - p[1]).abs();
                }
            }
            if hf > best_hf.0 {
                best_hf = (hf, bx, by);
            }
            if chroma > best_chroma.0 {
                best_chroma = (chroma, bx, by);
            }
        }
    }
    vec![
        ("detail".into(), best_hf.1, best_hf.2),
        ("color".into(), best_chroma.1, best_chroma.2),
        ("center".into(), w / 2 - size / 2, h / 2 - size / 2),
    ]
}

pub fn truth(a: &Args) -> Result<()> {
    let [input] = a.positional.as_slice() else {
        bail!("truth FILE --out DIR [--algos a,b,c]");
    };
    let out_dir = PathBuf::from(a.value("out").context("--out is required")?);
    std::fs::create_dir_all(&out_dir)?;
    let bytes = std::fs::read(input)?;
    let raw = hb_engine::raw::load(&bytes)?;
    let noise = hb_engine::noise::estimate(&raw.mosaic_view(), raw.visible, raw.clip);
    let (truth, cfa) = make_truth(&raw, &noise);
    let probe_clean = mosaic_of(&truth, cfa);
    let cam_to_xyz = hb_engine::convert::scoring_matrix_balanced(&raw);
    let algos = algos_from(a);

    let mut rows = Vec::new();
    let mut renders = Vec::new();
    // Noise multipliers: clean, the file's own level, and 16× variance
    // (about 4 stops up).
    for (tag, mult) in [("clean", 0.0), ("file", 1.0), ("x16", 16.0)] {
        let probe = if mult == 0.0 {
            probe_clean.clone()
        } else {
            let mut rng = Rng(0x5eed + mult as u64);
            let mut p = probe_clean.clone();
            for (i, v) in p.iter_mut().enumerate() {
                let c = cfa.color(i % truth.width, i / truth.width);
                let var = (noise.n0[c] + noise.n1[c] * (*v).max(0.0) as f64) * mult;
                *v += (rng.gauss() * var.sqrt()) as f32;
            }
            p
        };
        let model = NoiseModel {
            n0: noise.n0.map(|v| v * mult.max(0.25)),
            n1: noise.n1.map(|v| v * mult.max(0.25)),
        };
        score_algos(
            &truth,
            &probe,
            cfa,
            &algos,
            &model,
            &cam_to_xyz,
            tag,
            1.0,
            &mut rows,
            &mut renders,
        );
    }
    let table = score_table(&rows);
    println!("{table}");

    // The winner: lowest ΔE p95 averaged over noise levels.
    let mut by_algo: Vec<(&str, f64)> = Vec::new();
    for algo in &algos {
        let scores: Vec<&Scores> = rows.iter().filter(|r| r.algo == algo.name()).collect();
        let mean_p95 = scores.iter().map(|s| s.de_p95).sum::<f64>() / scores.len() as f64;
        by_algo.push((algo.name(), mean_p95));
    }
    by_algo.sort_by(|x, y| x.1.total_cmp(&y.1));
    println!("ranking by mean ΔE00 p95 over noise levels: {by_algo:?}");

    // Crops.
    let crops = pick_crops(&truth, 192);
    for (name, cx, cy) in &crops {
        imgio::save_crop_png(
            &truth,
            &cam_to_xyz_to_srgb(&cam_to_xyz),
            2.0,
            [*cx, *cy, 192, 192],
            &out_dir.join(format!("crop-{name}-truth.png")),
        )?;
        for (tag, img) in &renders {
            if tag.ends_with("-clean") || tag.ends_with("-file") {
                imgio::save_crop_png(
                    img,
                    &cam_to_xyz_to_srgb(&cam_to_xyz),
                    2.0,
                    [*cx, *cy, 192, 192],
                    &out_dir.join(format!("crop-{name}-{tag}.png")),
                )?;
            }
        }
    }
    let json = serde_json::json!({
        "file": input,
        "camera": format!("{} {}", raw.make, raw.model),
        "iso": raw.meta.iso,
        "rows": rows.iter().map(|r| serde_json::json!({
            "algo": r.algo, "noise": r.noise_tag, "psnr": r.psnr,
            "de_mean": r.de_mean, "de_p95": r.de_p95,
            "false_color": r.false_color, "zipper": r.zipper, "ms": r.ms,
        })).collect::<Vec<_>>(),
        "ranking": by_algo.iter().map(|(n, v)| serde_json::json!([n, v])).collect::<Vec<_>>(),
    });
    std::fs::write(
        out_dir.join("truth.json"),
        serde_json::to_vec_pretty(&json)?,
    )?;
    std::fs::write(out_dir.join("truth.md"), table)?;
    println!("report in {}", out_dir.display());
    Ok(())
}

fn cam_to_xyz_to_srgb(cam_to_xyz: &hb_color::mat3::Mat3) -> hb_color::mat3::Mat3 {
    hb_color::mat3::mul(&hb_color::space::SRGB_FROM_XYZ_D65, cam_to_xyz)
}

/// Synthetic targets with exact truth: a zone plate (moiré and false
/// color), a 5° slanted edge (MTF50) and fine color gratings.
pub fn synth(a: &Args) -> Result<()> {
    let out_dir = PathBuf::from(a.value("out").context("--out is required")?);
    std::fs::create_dir_all(&out_dir)?;
    let (w, h) = (768usize, 768usize);
    let cfa = CfaPattern::new([0, 1, 1, 2], 0, 0);
    let identity = hb_color::mat3::IDENTITY;
    let algos = algos_from(a);

    let scenes: Vec<(&str, Box<dyn Fn(usize, usize) -> [f32; 3]>)> = vec![
        (
            "zoneplate",
            Box::new(move |x, y| {
                let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
                let r2 = ((x as f64 - cx).powi(2) + (y as f64 - cy).powi(2)) / (w as f64);
                let v = 0.5 + 0.45 * (r2 * 0.9).cos();
                [v as f32; 3]
            }),
        ),
        (
            "edge",
            Box::new(move |x, y| {
                let d = x as f64 - (w as f64 * 0.5 + 0.0875 * y as f64);
                let v = if d < 0.0 { 0.15 } else { 0.85 };
                [v as f32; 3]
            }),
        ),
        (
            "gratings",
            Box::new(move |x, y| {
                // Vertical stripes whose period shrinks left to right,
                // colored in bands: neutral, red-tinted, blue-tinted.
                let period = 8.0 - 6.5 * (x as f64 / w as f64);
                let s = if (x as f64 / period) as u64 % 2 == 0 {
                    0.2
                } else {
                    0.8
                };
                let band = (y * 3) / h;
                match band {
                    0 => [s as f32; 3],
                    1 => [s as f32 * 1.3, s as f32, s as f32 * 0.8],
                    _ => [s as f32 * 0.8, s as f32, s as f32 * 1.3],
                }
            }),
        ),
    ];

    let mut all_rows = Vec::new();
    let mut summary = String::new();
    for (name, scene) in &scenes {
        let mut truth = RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                truth.data[y * w + x] = scene(x, y);
            }
        }
        let probe = mosaic_of(&truth, cfa);
        let mut rows = Vec::new();
        let mut renders = Vec::new();
        score_algos(
            &truth,
            &probe,
            cfa,
            &algos,
            &NoiseModel::default(),
            &identity,
            name,
            1.0,
            &mut rows,
            &mut renders,
        );
        if *name == "edge" {
            summary += "MTF50 (cycles/px): truth ";
            let t = metrics::mtf50_slanted_edge(Rgb::new(truth.flat(), w, h));
            summary += &format!("{:.3}", t.unwrap_or(0.0));
            for (tag, img) in &renders {
                let m = metrics::mtf50_slanted_edge(Rgb::new(img.flat(), w, h));
                summary += &format!(", {} {:.3}", tag, m.unwrap_or(0.0));
            }
            summary += "\n";
        }
        for (tag, img) in &renders {
            imgio::save_crop_png(
                img,
                &identity,
                1.0,
                [w / 2 - 128, h / 2 - 96, 256, 192],
                &out_dir.join(format!("synth-{tag}.png")),
            )?;
        }
        imgio::save_crop_png(
            &truth,
            &identity,
            1.0,
            [w / 2 - 128, h / 2 - 96, 256, 192],
            &out_dir.join(format!("synth-{name}-truth.png")),
        )?;
        all_rows.extend(rows);
    }
    let table = score_table(&all_rows);
    println!("{table}\n{summary}");
    std::fs::write(out_dir.join("synth.md"), format!("{table}\n{summary}"))?;
    Ok(())
}

const APP_DEFAULT: &str = "/Applications/RAWmakase.app/Contents/MacOS/rawmakase";

/// Probe DNGs for app-side comparison: a half-size ground truth from the
/// file, its re-mosaic as a Bayer DNG (the app demosaics it), the truth as
/// a linear DNG (no demosaic), and our conversions of the same mosaic.
/// With the app installed, renders everything with the flat preset and
/// scores the demosaics through the app's own pipeline.
pub fn appcheck(a: &Args) -> Result<()> {
    let [input] = a.positional.as_slice() else {
        bail!("appcheck FILE --out DIR [--algos a,b] [--app BIN]");
    };
    let out_dir = PathBuf::from(a.value("out").context("--out is required")?);
    std::fs::create_dir_all(&out_dir)?;
    let bytes = std::fs::read(input)?;
    let raw = hb_engine::raw::load(&bytes)?;
    let noise = hb_engine::noise::estimate(&raw.mosaic_view(), raw.visible, raw.clip);
    let (truth_bal, cfa) = make_truth(&raw, &noise);
    let (w, h) = (truth_bal.width, truth_bal.height);

    // Unbalance into camera space and keep everything below the probe's
    // white so the app applies no highlight recovery to the probes.
    let inv = [1.0 / raw.wb[0], 1.0, 1.0 / raw.wb[2]];
    let mut truth = truth_bal;
    let mut maxv = 0f32;
    for px in truth.data.iter_mut() {
        px[0] *= inv[0];
        px[2] *= inv[2];
        maxv = maxv.max(px[0]).max(px[1]).max(px[2]);
    }
    let scale = if maxv > 0.92 { 0.92 / maxv } else { 1.0 };
    if scale < 1.0 {
        for px in truth.data.iter_mut() {
            for c in px.iter_mut() {
                *c *= scale;
            }
        }
    }
    let probe = mosaic_of(&truth, cfa);
    let shot = hb_engine::convert::shot_info(&raw);
    let profile = hb_engine::convert::profile_for(&raw, hb_engine::convert::Look::Reference);
    let matrix = profile.matrix1;

    // Bayer probe for the app's demosaic.
    let bayer = hb_engine::dng::write_bayer(
        &probe,
        w,
        h,
        cfa.pattern_at(0, 0),
        &shot,
        &matrix,
        hb_engine::dng::flat_thumb(),
    );
    std::fs::write(out_dir.join("probe-mosaic.dng"), &bayer)?;
    // Truth as a linear DNG.
    let linear = hb_engine::dng::write_linear(
        &truth,
        &shot,
        &hb_engine::dng::EmbeddedProfile {
            profile: &profile,
            baseline_offset: 0.0,
        },
        hb_engine::dng::flat_thumb(),
    );
    std::fs::write(out_dir.join("probe-truth.dng"), &linear)?;

    // Our conversions of the same probe.
    let algos = match a.value("algos") {
        Some(_) => algos_from(a),
        None => vec![Algo::Lmmse, Algo::Rcd],
    };
    let balanced: Vec<f32> = probe
        .iter()
        .enumerate()
        .map(|(i, v)| v * raw.wb[cfa.color(i % w, i / w)])
        .collect();
    let m = Mosaic {
        data: &balanced,
        width: w,
        height: h,
        cfa,
    };
    for algo in &algos {
        let mut img = demosaic::run(*algo, &m, &noise);
        falsecolor::suppress(&mut img, &noise, 1.0);
        for px in img.data.iter_mut() {
            px[0] *= inv[0];
            px[2] *= inv[2];
        }
        let ours = hb_engine::dng::write_linear(
            &img,
            &shot,
            &hb_engine::dng::EmbeddedProfile {
                profile: &profile,
                baseline_offset: 0.0,
            },
            hb_engine::dng::flat_thumb(),
        );
        std::fs::write(
            out_dir.join(format!("probe-ours-{}.dng", algo.name())),
            ours,
        )?;
    }
    std::fs::write(out_dir.join("flat.xmp"), FLAT_XMP)?;

    // Render through the app when it is there.
    let app = a
        .value("app")
        .map(str::to_string)
        .unwrap_or_else(|| APP_DEFAULT.into());
    if !Path::new(&app).exists() {
        println!(
            "probes written to {}; RAWmakase not found at {app}, render them with:\n  rawmakase render probe-mosaic.dng mosaic.tiff --xmp flat.xmp",
            out_dir.display()
        );
        return Ok(());
    }
    let render = |name: &str| -> Result<PathBuf> {
        let dng = out_dir.join(format!("{name}.dng"));
        let tif = out_dir.join(format!("{name}.tiff"));
        let status = std::process::Command::new(&app)
            .args([
                "render",
                dng.to_str().unwrap(),
                tif.to_str().unwrap(),
                "--xmp",
                out_dir.join("flat.xmp").to_str().unwrap(),
                "--overwrite",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .status()?;
        if !status.success() {
            bail!("rawmakase render failed on {name}");
        }
        Ok(tif)
    };
    let t_truth = render("probe-truth")?;
    let truth_img = imgio::load_linear(&t_truth)?;
    let mut report = String::from("| source | ΔE00 mean | ΔE00 p95 | PSNR |\n|---|---|---|---|\n");
    let mut score = |name: &str| -> Result<()> {
        let tif = render(name)?;
        let img = imgio::load_linear(&tif)?;
        if (img.width, img.height) != (truth_img.width, truth_img.height) {
            bail!("size mismatch for {name}");
        }
        let a_ref = Rgb::new(truth_img.flat(), truth_img.width, truth_img.height);
        let b = Rgb::new(img.flat(), img.width, img.height);
        let de = metrics::de_stats(b, a_ref, &hb_color::space::XYZ_D65_FROM_SRGB, 8);
        let psnr = metrics::psnr(b, a_ref, 1.0);
        report += &format!(
            "| {name} | {:.3} | {:.3} | {:.2} |\n",
            de.mean, de.p95, psnr
        );
        Ok(())
    };
    score("probe-mosaic")?;
    for algo in &algos {
        score(&format!("probe-ours-{}", algo.name()))?;
    }
    println!("{report}");
    std::fs::write(out_dir.join("appcheck.md"), report)?;
    Ok(())
}

pub fn compare_tiff(a: &Args) -> Result<()> {
    let [pa, pb] = a.positional.as_slice() else {
        bail!("compare-tiff A B");
    };
    let ia = imgio::load_linear(Path::new(pa))?;
    let ib = imgio::load_linear(Path::new(pb))?;
    if (ia.width, ia.height) != (ib.width, ib.height) {
        bail!(
            "sizes differ: {}×{} vs {}×{}",
            ia.width,
            ia.height,
            ib.width,
            ib.height
        );
    }
    let ra = Rgb::new(ia.flat(), ia.width, ia.height);
    let rb = Rgb::new(ib.flat(), ib.width, ib.height);
    let de = metrics::de_stats(ra, rb, &hb_color::space::XYZ_D65_FROM_SRGB, 4);
    println!(
        "ΔE00 mean {:.3} p50 {:.3} p95 {:.3} max {:.2}; PSNR {:.2} dB",
        de.mean,
        de.p50,
        de.p95,
        de.max,
        metrics::psnr(ra, rb, 1.0)
    );
    Ok(())
}

pub fn bench(a: &Args) -> Result<()> {
    let [input] = a.positional.as_slice() else {
        bail!("bench FILE [--gpu] [--algo A]");
    };
    let options = crate::options_from(a)?;
    let bytes = std::fs::read(input)?;
    for round in 0..3 {
        let t = std::time::Instant::now();
        let c = hb_engine::convert::convert(&bytes, &options)?;
        let [d, dm, fs, hl] = c.times_ms;
        println!(
            "round {round}: total {:.0} ms (decode+calibrate {d:.0}, demosaic {dm:.0}{}, suppress {fs:.0}, highlights {hl:.0})",
            t.elapsed().as_secs_f64() * 1000.0,
            if c.used_gpu { " GPU" } else { " CPU" },
        );
    }
    Ok(())
}

/// Known-truth highlight check: an unclipped file is pushed by whole stops,
/// clipped where the sensor would, reconstructed, and scored against the
/// same push without the clip. Scores cover the clipped pixels only, with
/// the push taken back out, as a Highlights slider would show them.
pub fn clipcheck(a: &Args) -> Result<()> {
    let [input] = a.positional.as_slice() else {
        bail!("clipcheck FILE --out DIR [--push 1,2,3]");
    };
    let out_dir = PathBuf::from(a.value("out").context("--out is required")?);
    std::fs::create_dir_all(&out_dir)?;
    let options = crate::options_from(a)?;
    let pushes = a
        .value("push")
        .unwrap_or("0.5,1,1.5,2,3")
        .split(',')
        .map(|v| v.trim().parse::<f32>().context("--push takes stops"))
        .collect::<Result<Vec<_>>>()?;
    let bytes = std::fs::read(input)?;
    let mut raw = hb_engine::raw::load(&bytes)?;
    let share = hb_engine::highlights::clipped_share(&raw);
    if share > 1e-5 {
        bail!(
            "{:.4}% of {input} is clipped already; the truth must be whole",
            share * 100.0
        );
    }
    let original = raw.mosaic.clone();
    let cam_to_xyz = hb_engine::convert::scoring_matrix_balanced(&raw);
    let to_srgb = cam_to_xyz_to_srgb(&cam_to_xyz);
    let [l, t, w, h] = raw.visible;

    let develop = |raw: &hb_engine::raw::RawImage| -> RgbImage {
        let noise = hb_engine::noise::estimate(&raw.mosaic_view(), raw.visible, raw.clip);
        let balanced = hb_engine::raw::balance(raw);
        let m = Mosaic {
            data: &balanced,
            width: raw.width,
            height: raw.height,
            cfa: raw.cfa,
        };
        let mut img = demosaic::run(options.algo, &m, &noise);
        falsecolor::suppress(&mut img, &noise, options.suppress);
        img
    };
    raw.mosaic = original.clone();
    let truth = develop(&raw);
    save_small(
        &truth,
        raw.visible,
        &to_srgb,
        1.0,
        &out_dir.join("truth.png"),
    )?;

    let mut report = String::from(
        "| push EV | clipped (some / all channels) | method | ΔE00 mean | ΔE00 p95 | ΔE00 max | green error mean |\n|---|---|---|---|---|---|---|\n",
    );
    for ev in pushes {
        let gain = 2f32.powf(ev);
        for (i, v) in raw.mosaic.iter_mut().enumerate() {
            let c = raw.cfa.channel4(i % raw.width, i / raw.width);
            *v = (original[i] * gain).min(raw.clip[c]);
        }
        let clipped = develop(&raw);
        let mask = hb_engine::highlights::clip_mask(&raw);
        let mut rebuilt = RgbImage::new(raw.width, raw.height);
        rebuilt.data.copy_from_slice(&clipped.data);
        hb_engine::highlights::run(&raw, &mut rebuilt, options.neutral_pull);
        for (name, img) in [("none", &clipped), ("rebuilt", &rebuilt)] {
            let mut des = Vec::new();
            let mut green = 0f64;
            let (mut some, mut all) = (0usize, 0usize);
            for y in t..t + h {
                for x in l..l + w {
                    let bits = mask[y * raw.width + x];
                    if bits == 0 {
                        continue;
                    }
                    some += 1;
                    all += (bits == 7) as usize;
                    let p = img.at(x, y).map(|v| (v / gain) as f64);
                    let q = truth.at(x, y).map(|v| v as f64);
                    let lab = |p: &[f64; 3]| {
                        hb_color::space::xyz_to_lab(
                            &hb_color::mat3::mul_vec(&cam_to_xyz, p),
                            &hb_color::space::WP_D65,
                        )
                    };
                    des.push(hb_color::de::ciede2000(&lab(&p), &lab(&q)));
                    // Green against red and blue: negative reads magenta.
                    let tint = |p: &[f64; 3]| 2.0 * p[1] / (p[0] + p[2]).max(1e-6);
                    green += tint(&p) / tint(&q).max(1e-6) - 1.0;
                }
            }
            if des.is_empty() {
                continue;
            }
            des.sort_by(f64::total_cmp);
            let n = des.len();
            let area = (w * h) as f64 / 100.0;
            report += &format!(
                "| +{ev} | {:.2}% / {:.2}% | {name} | {:.2} | {:.2} | {:.2} | {:+.1}% |\n",
                some as f64 / area,
                all as f64 / area,
                des.iter().sum::<f64>() / n as f64,
                des[(n as f64 * 0.95) as usize],
                des[n - 1],
                green / n as f64 * 100.0,
            );
            save_small(
                img,
                raw.visible,
                &to_srgb,
                1.0 / gain as f64,
                &out_dir.join(format!("push{ev}-{name}.png")),
            )?;
        }
    }
    println!("{report}");
    std::fs::write(out_dir.join("clipcheck.md"), report)?;
    Ok(())
}

/// The visible area as a small PNG, every eighth pixel box-averaged.
fn save_small(
    img: &RgbImage,
    [l, t, w, h]: [usize; 4],
    m: &hb_color::mat3::Mat3,
    exposure: f64,
    path: &Path,
) -> Result<()> {
    const N: usize = 8;
    let mut small = RgbImage::new(w / N, h / N);
    for y in 0..h / N {
        for x in 0..w / N {
            let mut acc = [0f32; 3];
            for dy in 0..N {
                for dx in 0..N {
                    let p = img.at(l + x * N + dx, t + y * N + dy);
                    for c in 0..3 {
                        acc[c] += p[c] / (N * N) as f32;
                    }
                }
            }
            small.data[y * (w / N) + x] = acc;
        }
    }
    imgio::save_crop_png(&small, m, exposure, [0, 0, w / N, h / N], path)
}

/// GPU against CPU on the real file: the ported pipeline must match.
pub fn parity(a: &Args) -> Result<()> {
    let [input] = a.positional.as_slice() else {
        bail!("parity FILE");
    };
    let bytes = std::fs::read(input)?;
    let raw = hb_engine::raw::load(&bytes)?;
    let noise = hb_engine::noise::estimate(&raw.mosaic_view(), raw.visible, raw.clip);
    let balanced = hb_engine::raw::balance(&raw);
    let m = Mosaic {
        data: &balanced,
        width: raw.width,
        height: raw.height,
        cfa: raw.cfa,
    };
    let compare = |name: &str, cpu: &RgbImage, gpu: &RgbImage, tol: f32| -> Result<()> {
        let mut max_d = 0f32;
        let mut mean_d = 0f64;
        let [l, t, w, h] = raw.visible;
        for y in t + 16..t + h - 16 {
            for x in l + 16..l + w - 16 {
                let pa = cpu.at(x, y);
                let pb = gpu.at(x, y);
                for c in 0..3 {
                    let d = (pa[c] - pb[c]).abs();
                    max_d = max_d.max(d);
                    mean_d += d as f64;
                }
            }
        }
        mean_d /= ((w - 32) * (h - 32) * 3) as f64;
        println!("GPU vs CPU ({name}): max |Δ| {max_d:.2e}, mean |Δ| {mean_d:.2e}");
        if max_d > tol {
            bail!("parity gate failed for {name}: max {max_d:.2e} > {tol:.0e}");
        }
        Ok(())
    };
    let cpu = demosaic::run(Algo::Lmmse, &m, &noise);
    let gpu = hb_engine::gpu::demosaic(&m, Algo::Lmmse, &noise)?;
    compare("lmmse", &cpu, &gpu, 2e-3)?;
    let mut cpu_s = demosaic::run(Algo::Lmmse, &m, &noise);
    hb_engine::falsecolor::suppress(&mut cpu_s, &noise, 1.0);
    let gpu_s = hb_engine::gpu::demosaic_with(&m, Algo::Lmmse, &noise, 1.0)?;
    compare("lmmse+suppress", &cpu_s, &gpu_s, 5e-3)?;
    println!("parity gates passed");
    Ok(())
}
