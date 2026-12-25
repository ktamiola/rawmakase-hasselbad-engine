//! The Hasselblad engine extension's program. With `--film-window` it is
//! the Film Magazine window instead (the extension's `film` command starts
//! it as its own process, so a window crash cannot stop conversions).
#![forbid(unsafe_code)]

use std::path::PathBuf;

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--film-window") {
        let value = |name: &str| -> Option<PathBuf> {
            args.iter()
                .position(|a| a == name)
                .and_then(|i| args.get(i + 1))
                .map(PathBuf::from)
        };
        // In the package the program runs in the package folder, where the
        // baked assets live beside it.
        let assets = value("--assets").unwrap_or_else(|| PathBuf::from("assets/film"));
        let app_bin = value("--app").unwrap_or_else(|| {
            PathBuf::from("/Applications/RAWmakase.app/Contents/MacOS/rawmakase")
        });
        let data_dir =
            value("--data-dir").unwrap_or_else(hb_rawmakase_ext::appctl::default_data_dir);
        // Development-only switches, for screenshots of known states;
        // the extension itself never passes them.
        let text = |name: &str| value(name).map(|p| p.to_string_lossy().to_string());
        let dev = hb_rawmakase_ext::window::Dev {
            shot: value("--shot"),
            select: text("--select"),
            filter: text("--filter").and_then(|p| p.parse().ok()),
            wipe: text("--wipe").and_then(|p| p.parse().ok()),
            size: text("--size").and_then(|s| {
                let (w, h) = s.split_once('x')?;
                Some([w.parse().ok()?, h.parse().ok()?])
            }),
            strength: text("--strength").and_then(|p| p.parse().ok()),
            grain: text("--grain"),
            view: text("--view"),
            browse: text("--browse"),
            compare: text("--compare"),
            strip: text("--strip").and_then(|p| p.parse().ok()),
            fav: text("--fav"),
            assume_ready: args.iter().any(|a| a == "--assume-ready"),
        };
        if let Err(e) = hb_rawmakase_ext::window::run(hb_rawmakase_ext::window::Options {
            assets,
            app_bin,
            data_dir,
            dev,
        }) {
            eprintln!("film window: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    hb_rawmakase_ext::extension().run()
}
