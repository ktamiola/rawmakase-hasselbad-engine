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
        let dev = hb_rawmakase_ext::window::Dev {
            shot: value("--shot"),
            select: value("--select").map(|p| p.to_string_lossy().to_string()),
            filter: value("--filter").and_then(|p| p.to_string_lossy().parse().ok()),
            wipe: value("--wipe").and_then(|p| p.to_string_lossy().parse().ok()),
            size: value("--size").and_then(|p| {
                let s = p.to_string_lossy();
                let (w, h) = s.split_once('x')?;
                Some([w.parse().ok()?, h.parse().ok()?])
            }),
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
