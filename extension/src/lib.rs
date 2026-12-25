//! The Hasselblad engine as a RAWmakase extension (stage 1 of the plan:
//! the app unchanged).
//!
//! - The **Convert with Hasselblad Engine** command takes the selection,
//!   queues every 3FR/FFF (and Bayer DNG) on a worker thread and returns
//!   at once — conversion outlives the request's 30-second deadline.
//! - The worker converts each file through `hb-engine` and writes
//!   `<name>-HB.dng` into a subfolder beside the original.
//! - The **Converted DNGs** photo source, when turned on for a catalog,
//!   gets each batch reported so the DNGs appear in the Library by
//!   themselves; with the source off the files still land on disk and a
//!   notification says where.
#![forbid(unsafe_code)]

pub mod appctl;
pub mod tiles;
pub mod window;

use rawmakase_extension::protocol::method::{Level, SourceReport, SourceStarted};
use rawmakase_extension::{Context, Extension, Host, RemoteError, Source};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

/// What the command and the worker share: the job queue and the source's
/// live scope.
struct Shared {
    jobs: mpsc::Sender<Job>,
    scope: Mutex<Option<u64>>,
}

struct Job {
    host: Host,
    paths: Vec<PathBuf>,
    options: hb_engine::convert::Options,
    subfolder: String,
}

/// The extension: one command, one source, one worker.
pub fn extension() -> Extension {
    let (tx, rx) = mpsc::channel::<Job>();
    let shared = Arc::new(Shared {
        jobs: tx,
        scope: Mutex::new(None),
    });
    let worker_shared = shared.clone();
    std::thread::spawn(move || {
        while let Ok(job) = rx.recv() {
            run_job(&worker_shared, job);
        }
    });

    let command_shared = shared.clone();
    let film_window: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));
    Extension::new()
        .command("convert", move |cx: &Context, run| {
            convert_command(&command_shared, cx, run)
        })
        .command("film", move |cx: &Context, _run| {
            film_command(&film_window, cx)
        })
        .source("converted", Converted { shared })
}

/// Opens the Film Magazine window as its own process; a second run while
/// it is open just says so.
fn film_command(
    window: &Arc<Mutex<Option<std::process::Child>>>,
    cx: &Context,
) -> Result<Value, RemoteError> {
    let mut slot = window.lock().unwrap();
    if let Some(child) = slot.as_mut() {
        if matches!(child.try_wait(), Ok(None)) {
            let _ = cx.host().status(Some("Film Magazine is already open"));
            return Ok(json!({"opened": false, "already": true}));
        }
    }
    let exe = std::env::current_exe().map_err(|e| {
        RemoteError::new(
            rawmakase_extension::ErrorCode::Busy,
            format!("the program's own path is unknown: {e}"),
        )
    })?;
    let child = std::process::Command::new(exe)
        .arg("--film-window")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| {
            RemoteError::new(
                rawmakase_extension::ErrorCode::Busy,
                format!("the window did not start: {e}"),
            )
        })?;
    *slot = Some(child);
    Ok(json!({"opened": true}))
}

/// Extensions the engine converts.
fn is_input(path: &std::path::Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("3fr" | "fff" | "dng")
    ) && !is_own_output(path)
}

/// A DNG this engine wrote (`<name>-HB.dng`): already linear, so
/// converting it again can only fail. Left out of selections quietly.
fn is_own_output(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dng"))
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.to_ascii_uppercase().ends_with("-HB"))
}

fn convert_command(
    shared: &Arc<Shared>,
    cx: &Context,
    run: rawmakase_extension::protocol::method::CommandRun,
) -> Result<Value, RemoteError> {
    let settings = cx.settings();
    let mut options = hb_engine::convert::Options::default();
    if settings.get("look").and_then(Value::as_str) == Some("Natural") {
        options.look = hb_engine::convert::Look::Natural;
    }
    options.gpu = settings.get("gpu").and_then(Value::as_bool).unwrap_or(true);
    let subfolder = settings
        .get("subfolder")
        .and_then(Value::as_str)
        .unwrap_or("HB")
        .trim()
        .to_string();
    let subfolder = if subfolder.is_empty() {
        "HB".into()
    } else {
        subfolder
    };

    let photos = run.target.map(|t| t.photos).unwrap_or_default();
    let all: Vec<PathBuf> = photos.into_iter().map(|p| p.path).collect();
    let own_outputs = all.iter().filter(|p| is_own_output(p)).count();
    let paths: Vec<PathBuf> = all.into_iter().filter(|p| is_input(p)).collect();
    let skipped = if paths.is_empty() {
        return Err(RemoteError::new(
            rawmakase_extension::ErrorCode::InvalidRequest,
            if own_outputs > 0 {
                "the selection holds only DNGs this engine already converted (…-HB.dng); \
                 select the original 3FR or FFF files instead"
            } else {
                "the selection has no 3FR, FFF or Bayer DNG files"
            },
        ));
    } else {
        0
    };
    let queued = paths.len();
    shared
        .jobs
        .send(Job {
            host: cx.host().clone(),
            paths,
            options,
            subfolder,
        })
        .map_err(|_| {
            RemoteError::new(
                rawmakase_extension::ErrorCode::Busy,
                "the conversion worker is gone",
            )
        })?;
    let _ = cx
        .host()
        .status(Some(&format!("Hasselblad Engine: {queued} queued")));
    Ok(json!({"queued": queued, "skipped": skipped}))
}

fn run_job(shared: &Arc<Shared>, job: Job) {
    let total = job.paths.len();
    // Written files per parent folder, for one report per folder.
    let mut written: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    let mut failed = 0usize;
    let mut skipped = 0usize;
    for (i, path) in job.paths.iter().enumerate() {
        let _ = job.host.status(Some(&format!(
            "Hasselblad Engine: {} of {total}: {}",
            i + 1,
            path.file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default()
        )));
        match convert_one(path, &job.options, &job.subfolder) {
            Ok(Some(out)) => {
                let folder = out
                    .parent()
                    .unwrap_or(std::path::Path::new("/"))
                    .to_path_buf();
                written.entry(folder).or_default().push(out);
            }
            Ok(None) => skipped += 1,
            Err(e) => {
                failed += 1;
                let _ = job
                    .host
                    .notify(Level::Warning, &format!("{}: {e:#}", path.display()));
            }
        }
    }
    let _ = job.host.status(None);
    let converted: usize = written.values().map(Vec::len).sum();
    // Report into the live scope so the catalog picks the DNGs up.
    let scope = *shared.scope.lock().unwrap();
    let mut reported = false;
    if let Some(scope) = scope {
        reported = true;
        for (folder, files) in &written {
            let report = SourceReport {
                source: "converted".into(),
                scope,
                folder: folder.clone(),
                files: files.clone(),
                show: true,
                negative: None,
            };
            // `busy` is retried by the SDK; a stopped scope is final.
            if job.host.report(report).is_err() {
                reported = false;
            }
        }
    }
    if (converted, skipped, failed) == (0, 0, 0) {
        return;
    }
    // The app prefixes notifications with the extension's name already.
    let mut summary = format!("{converted} converted");
    if skipped > 0 {
        summary += &format!(", {skipped} already done");
    }
    if failed > 0 {
        summary += &format!(", {failed} failed");
    }
    if !reported && converted > 0 {
        summary +=
            " — turn the Converted DNGs source on for this catalog (or add the output folder) to see them";
    }
    let _ = job.host.notify(
        if failed > 0 {
            Level::Warning
        } else {
            Level::Info
        },
        &summary,
    );
}

/// Converts one file; `Ok(None)` when the output already exists.
fn convert_one(
    path: &std::path::Path,
    options: &hb_engine::convert::Options,
    subfolder: &str,
) -> anyhow::Result<Option<PathBuf>> {
    let parent = path.parent().unwrap_or(std::path::Path::new("."));
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "photo".into());
    let out_dir = parent.join(subfolder);
    let out = out_dir.join(format!("{stem}-HB.dng"));
    if out.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(path)?;
    let (dng, _) = hb_engine::convert::convert_to_dng(&bytes, options)?;
    std::fs::create_dir_all(&out_dir)?;
    // Atomic placement: no half-written DNG is ever reported.
    let part = out_dir.join(format!(".{stem}-HB.dng.part"));
    std::fs::write(&part, &dng)?;
    std::fs::rename(&part, &out)?;
    Ok(Some(out))
}

/// The photo source: it only tracks the live scope; reporting happens from
/// the worker when a batch finishes.
struct Converted {
    shared: Arc<Shared>,
}

impl Source for Converted {
    fn start(&mut self, _host: Host, started: SourceStarted) -> Result<(), RemoteError> {
        *self.shared.scope.lock().unwrap() = Some(started.scope);
        Ok(())
    }
    fn stop(&mut self, scope: u64) {
        let mut current = self.shared.scope.lock().unwrap();
        if *current == Some(scope) {
            *current = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawmakase_extension::mock::MockHost;
    use rawmakase_extension::protocol::method::{AppEvent, Photo, Snapshot};
    use std::path::Path;

    /// A tiny Bayer DNG the engine can convert, in a temp folder.
    fn probe_raw(dir: &Path) -> PathBuf {
        let (w, h) = (64usize, 48usize);
        let mosaic: Vec<f32> = (0..w * h)
            .map(|i| 0.1 + 0.5 * ((i % 97) as f32 / 97.0))
            .collect();
        let shot = hb_engine::dng::ShotInfo {
            make: "Hasselblad".into(),
            model: "X1D".into(),
            orientation: 1,
            neutral: [0.6354, 1.0, 0.3868],
            iso: 100.0,
            shutter: 0.01,
            aperture: 4.0,
            focal: 45.0,
            ..Default::default()
        };
        let bytes = hb_engine::dng::write_bayer(
            &mosaic,
            w,
            h,
            [0, 1, 1, 2],
            &shot,
            &hb_color::profile::X1D_XYZ_TO_CAM_D65,
            hb_engine::dng::flat_thumb(),
        );
        let path = dir.join("shot.dng");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// The command queues, the worker converts, and the batch is reported
    /// into the live scope with the written DNG.
    #[test]
    fn converts_the_selection_and_reports_into_the_scope() {
        let dir = std::env::temp_dir().join(format!("hb-ext-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let raw = probe_raw(&dir);

        let mock = MockHost::start_with(extension(), |method, _params| {
            Ok(match method {
                "source.report" => json!({"added": 1, "photos": [], "refused": []}),
                _ => Value::Null,
            })
        });
        mock.hello().expect("hello");
        mock.event(AppEvent::SourceStarted(SourceStarted {
            source: "converted".into(),
            scope: 7,
            catalog: "Photos".into(),
        }));
        let reply = mock
            .run_command(
                "convert",
                Some(Snapshot {
                    token: "t".into(),
                    photos: vec![Photo {
                        id: 1,
                        path: raw.clone(),
                        settings: Default::default(),
                        error: None,
                    }],
                }),
                Value::Null,
            )
            .expect("command");
        assert_eq!(reply["queued"], 1);

        // The worker reports once the DNG is written.
        let recorded = mock.wait_for(|r| {
            r.iter().any(|rec| matches!(rec,
                rawmakase_extension::mock::Recorded::Request { method, .. } if method == "source.report"))
        });
        let out = dir.join("HB").join("shot-HB.dng");
        assert!(out.exists(), "DNG not written");
        let report = recorded
            .iter()
            .find_map(|rec| match rec {
                rawmakase_extension::mock::Recorded::Request { method, params, .. }
                    if method == "source.report" =>
                {
                    Some(params.clone())
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(report["scope"], 7);
        assert_eq!(report["files"][0], out.to_string_lossy().as_ref());
        // The DNG is substantial; that it opens in the decoder the app
        // uses is covered by hb-engine's round-trip tests.
        let bytes = std::fs::read(&out).unwrap();
        assert!(bytes.len() > 1000);

        // A second run skips the existing output.
        let reply = mock
            .run_command(
                "convert",
                Some(Snapshot {
                    token: "t".into(),
                    photos: vec![Photo {
                        id: 1,
                        path: raw,
                        settings: Default::default(),
                        error: None,
                    }],
                }),
                Value::Null,
            )
            .expect("command");
        assert_eq!(reply["queued"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The version RAWmakase shows for the extension is the one its DNGs
    /// carry.
    #[test]
    fn the_manifest_has_the_engine_version() {
        let version = concat!("version = \"", env!("CARGO_PKG_VERSION"), "\"");
        let manifest = include_str!("../rawmakase-extension.toml");
        assert!(manifest.lines().any(|l| l == version), "want {version}");
    }

    /// The engine never re-converts its own outputs: `-HB.dng` files
    /// are left out of selections, and a selection of only those is
    /// refused with a pointer back to the originals.
    #[test]
    fn leaves_its_own_outputs_alone() {
        assert!(is_own_output(Path::new("/x/HB/B0001869-HB.dng")));
        assert!(is_own_output(Path::new("/x/HB/b0001869-hb.DNG")));
        assert!(!is_own_output(Path::new("/x/B0001869.dng")));
        assert!(!is_own_output(Path::new("/x/B0001869-HB.3fr")));
        assert!(!is_input(Path::new("/x/HB/B0001869-HB.dng")));
        assert!(is_input(Path::new("/x/B0001869.3FR")));
        let mock = MockHost::start(extension());
        mock.hello().expect("hello");
        let err = mock
            .run_command(
                "convert",
                Some(Snapshot {
                    token: "t".into(),
                    photos: vec![Photo {
                        id: 1,
                        path: "/tmp/shot-HB.dng".into(),
                        settings: Default::default(),
                        error: None,
                    }],
                }),
                Value::Null,
            )
            .unwrap_err();
        assert_eq!(err.code, rawmakase_extension::ErrorCode::InvalidRequest);
        assert!(err.message.contains("already converted"), "{}", err.message);
    }

    /// A selection without inputs is refused.
    #[test]
    fn refuses_a_selection_without_raw_files() {
        let mock = MockHost::start(extension());
        mock.hello().expect("hello");
        let err = mock
            .run_command(
                "convert",
                Some(Snapshot {
                    token: "t".into(),
                    photos: vec![Photo {
                        id: 1,
                        path: "/tmp/x.jpg".into(),
                        settings: Default::default(),
                        error: None,
                    }],
                }),
                Value::Null,
            )
            .unwrap_err();
        assert_eq!(err.code, rawmakase_extension::ErrorCode::InvalidRequest);
        assert!(err.message.contains("3FR"), "{}", err.message);
    }
}
