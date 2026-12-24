//! `hb`: the Hasselblad engine's command line.

mod filmcmd;
mod harness;
mod imgio;
mod inspect;

use anyhow::{bail, Context, Result};
use hb_engine::convert::{Look, Options};
use hb_engine::demosaic::Algo;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(args) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

/// A tiny flag parser: positionals plus `--key value` / `--switch`.
pub struct Args {
    pub positional: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

impl Args {
    fn parse(args: &[String], value_flags: &[&str]) -> Args {
        let mut positional = Vec::new();
        let mut flags = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if let Some(name) = a.strip_prefix("--") {
                if value_flags.contains(&name) && i + 1 < args.len() {
                    flags.push((name.to_string(), Some(args[i + 1].clone())));
                    i += 2;
                    continue;
                }
                flags.push((name.to_string(), None));
            } else {
                positional.push(a.clone());
            }
            i += 1;
        }
        Args { positional, flags }
    }
    pub fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|(n, _)| n == name)
    }
    pub fn value(&self, name: &str) -> Option<&str> {
        self.flags
            .iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, v)| v.as_deref())
    }
}

const VALUE_FLAGS: &[&str] = &[
    "out",
    "algo",
    "algos",
    "look",
    "suppress",
    "noise",
    "app",
    "scale",
    "crop",
    "neutral-pull",
    "exposure",
    "shading",
    "push",
    "films",
    "venv",
    "n",
    "assets",
    "data-dir",
];

pub(crate) fn options_from(a: &Args) -> Result<Options> {
    let mut o = Options::default();
    if let Some(algo) = a.value("algo") {
        o.algo = Algo::parse(algo).with_context(|| format!("unknown algorithm {algo}"))?;
    }
    if let Some(s) = a.value("suppress") {
        o.suppress = s.parse()?;
    }
    if a.flag("no-suppress") {
        o.suppress = 0.0;
    }
    if a.flag("no-highlights") {
        o.highlights = false;
    }
    if a.flag("no-hot-pixels") {
        o.hot_pixels = false;
    }
    if let Some(p) = a.value("neutral-pull") {
        o.neutral_pull = p.parse()?;
    }
    if let Some(look) = a.value("look") {
        o.look = match look {
            "reference" => Look::Reference,
            "natural" => Look::Natural,
            other => bail!("unknown look {other} (reference|natural)"),
        };
    }
    if a.flag("gpu") {
        o.gpu = true;
    }
    if let Some(path) = a.value("shading") {
        let json = std::fs::read_to_string(path)?;
        o.shading = Some(
            hb_engine::shading::Shading::from_json(&json)
                .with_context(|| format!("not a shading map: {path}"))?,
        );
    }
    Ok(o)
}

fn run(args: Vec<String>) -> Result<()> {
    let Some(cmd) = args.first().cloned() else {
        print_help();
        return Ok(());
    };
    let a = Args::parse(&args[1..], VALUE_FLAGS);
    match cmd.as_str() {
        "inspect" => {
            for p in &a.positional {
                inspect::inspect(PathBuf::from(p))?;
            }
            Ok(())
        }
        "convert" => {
            let [input] = a.positional.as_slice() else {
                bail!("convert FILE --out out.dng [--algo X] [--look natural] [--gpu]");
            };
            let out = PathBuf::from(a.value("out").context("--out is required")?);
            let options = options_from(&a)?;
            let bytes = std::fs::read(input)?;
            let t = std::time::Instant::now();
            let (dng, c) = hb_engine::convert::convert_to_dng(&bytes, &options)?;
            std::fs::write(&out, &dng)?;
            let [d, dm, fs, hl] = c.times_ms;
            println!(
                "{} {}: {}×{} → {} ({:.1} MB) in {:.0} ms (decode {d:.0}, demosaic {dm:.0}{}, suppress {fs:.0}, highlights {hl:.0}); {} hot pixels",
                c.raw.make,
                c.raw.model,
                c.rgb.width,
                c.rgb.height,
                out.display(),
                dng.len() as f64 / 1e6,
                t.elapsed().as_secs_f64() * 1000.0,
                if c.used_gpu { " on GPU" } else { "" },
                c.hot_fixed,
            );
            Ok(())
        }
        "film" => filmcmd::film(&a),
        "truth" => harness::truth(&a),
        "synth" => harness::synth(&a),
        "appcheck" => harness::appcheck(&a),
        "compare-tiff" => harness::compare_tiff(&a),
        "clipcheck" => harness::clipcheck(&a),
        "bench" => harness::bench(&a),
        "parity" => harness::parity(&a),
        "flatfield" => {
            let [input] = a.positional.as_slice() else {
                bail!("flatfield FLAT_RAW --out map.json");
            };
            let out = PathBuf::from(a.value("out").context("--out is required")?);
            let bytes = std::fs::read(input)?;
            let raw = hb_engine::raw::load(&bytes)?;
            let fit = hb_engine::shading::fit_flat(&raw)
                .context("could not fit a shading map (is this an even, unclipped flat?)")?;
            std::fs::write(&out, fit.to_json())?;
            println!(
                "fitted {} ({} {} {}): corner gains r {:.3} g {:.3} b {:.3} → {}",
                input,
                raw.make,
                raw.model,
                raw.meta.lens,
                fit.gain(0, 1.0),
                fit.gain(1, 1.0),
                fit.gain(2, 1.0),
                out.display()
            );
            Ok(())
        }
        "flat-xmp" => {
            let out = PathBuf::from(a.value("out").context("--out is required")?);
            std::fs::write(&out, harness::FLAT_XMP)?;
            println!("wrote {}", out.display());
            Ok(())
        }
        other => {
            print_help();
            bail!("unknown command {other}");
        }
    }
}

fn print_help() {
    eprintln!(
        "hb — Hasselblad engine CLI
  inspect FILE...                      decode facts, maker-note study, saturation analysis
  convert FILE --out X.dng [--algo A] [--look natural] [--gpu] [--no-suppress] [--no-highlights]
  truth FILE --out DIR [--algos a,b]   known-truth demosaic comparison from a real file
  synth --out DIR                      synthetic zone-plate and slanted-edge comparison
  appcheck FILE --out DIR [--app BIN]  probe DNGs rendered through RAWmakase for side-by-side scoring
  compare-tiff A B [--crop x,y,w,h]    ΔE2000 between two 16-bit renders
  clipcheck FILE --out DIR [--push 1,2,3]  highlight reconstruction against a known truth
  bench FILE [--gpu] [--algo A]        pipeline timings
  parity FILE                          GPU vs CPU difference
  flatfield FLAT_RAW --out map.json    fit a per-lens shading map from a flat shot
  flat-xmp --out flat.xmp              the neutral develop preset for app comparisons
  film bake|check|install              the film looks: bake through spektrafilm and the
                                       B&W model, check against the app, install

convert also takes --shading map.json to divide a fitted map out."
    );
}
