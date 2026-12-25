//! Names the build for the DNGs it writes (`HB_ENGINE_BUILD`): the last
//! commit that touched the code deciding the pixels, so the name changes
//! exactly when that code does, whether or not anyone bumped the version.
//! With uncommitted changes a hash of the sources is added, as two such
//! builds can differ.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The crates that decide what a conversion looks like.
const CRATES: [&str; 2] = [".", "../hb-color"];

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    out.status.success().then(|| text.trim().to_string())
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// FNV-1a over the sources' names and contents.
fn source_hash() -> String {
    let mut paths = Vec::new();
    for c in CRATES {
        files(&Path::new(c).join("src"), &mut paths);
        paths.push(Path::new(c).join("Cargo.toml"));
    }
    paths.sort();
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for p in paths {
        let name = p.to_string_lossy().into_owned().into_bytes();
        for b in name.into_iter().chain(std::fs::read(&p).unwrap_or_default()) {
            hash = (hash ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{:08x}", (hash >> 32) as u32)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for c in CRATES {
        println!("cargo:rerun-if-changed={c}/src");
        println!("cargo:rerun-if-changed={c}/Cargo.toml");
    }
    // Commits and checkouts, which can change the name but no source.
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
        if Path::new(&log).exists() {
            println!("cargo:rerun-if-changed={log}");
        }
    }

    let [a, b] = CRATES;
    let commit = git(&["log", "-1", "--format=%h", "--abbrev=7", "--", a, b])
        .filter(|c| !c.is_empty());
    let clean = git(&["status", "--porcelain", "--", a, b]).is_some_and(|s| s.is_empty());
    let build = match commit {
        Some(c) if clean => c,
        Some(c) => format!("{c}-modified.{}", source_hash()),
        None => format!("source.{}", source_hash()),
    };
    println!("cargo:rustc-env=HB_ENGINE_BUILD={build}");
}
