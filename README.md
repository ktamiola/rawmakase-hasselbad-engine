# Hasselblad 50 MP RAW engine for RAWmakase

A Rust, GPU-accelerated RAW conversion engine for the Hasselblad X1D,
X1D II 50C and CFV II 50C, built to out-resolve and out-color the stock
pipelines. It loads into [RAWmakase](https://github.com/pch/rawmakase) two
ways:

- **Stage 1 (works today, app unmodified):** the `extension/` package adds
  a *Convert with Hasselblad Engine* command and a *Converted DNGs* photo
  source; conversions land beside the originals as linear DNGs the app
  edits like any raw.
- **Stage 2 (proposed upstream):** a live `[[raw-converter]]` extension
  hook, defined and tested in draft PR
  [pch/rawmakase#1743](https://github.com/pch/rawmakase/pull/1743).

Measured results, methods and open gates: **[eval/report.md](eval/report.md)**.
Headline: on known-truth probes rendered through RAWmakase's own pipeline,
the engine beats the app's demosaic on both public samples (ΔE00 p95 4.91
vs 7.58 at ISO 100; 4.60 vs 4.97 at ISO 1600; +5.2 dB / +0.5 dB PSNR), and
converts the 51 MP frame in 0.77 s on an M2 Max.

The extension also carries **HB Film**: 16 simulated analogue film stocks
(Portra 160/400/800, Ektar 100, Gold 200, Pro 400H, Ektachrome E100,
Provia 100F, Velvia 100, Kodachrome 64, Tri-X 400, HP5 Plus, FP4 Plus,
T-Max 100, Delta 100, Acros II — the black and white ones each with
yellow, orange and red contrast filters) as ordinary RAWmakase looks and
presets, and a **Film Magazine** window that browses them on your own
photo and loads one in a click. See [HB Film](#hb-film) below.

## What the pipeline does

1. Decode via `rawmakase-raw` pinned to the app release it targets (the
   same bits the app sees), plus this engine's own metadata walker for the
   maker-note calibration the stock pipeline ignores.
2. Calibrate: measured per-file saturation plateau, per-channel black,
   signal-dependent noise model, conservative hot-pixel suppression that
   spares speculars, optional fitted per-lens shading maps (vignetting and
   the wide-lens magenta edge cast).
3. Demosaic: Zhang–Wu LMMSE (chosen by a known-truth evaluation over five
   implementations, steered by the measured noise model), then Nyquist
   false-color suppression. Bit-matched wgpu/WGSL port (max |Δ| 2.4e-7).
4. Reconstruct clipped highlights from surrounding color (ratio pyramid),
   kept as up to 4 stops of fp16 headroom the editor can pull back.
5. Write a linear DNG with the camera's own per-body color calibration
   embedded (Reference), or with a subtle banding-gated look on top
   (Natural). The DNG round-trips through `rawmakase-raw` in the tests and
   opens in RAWmakase and Lightroom.
   The source's metadata comes along: the EXIF (lens, dates, exposure,
   serial numbers), GPS, XMP, IPTC and Hasselblad's maker note.
   `Software` names the engine that wrote the file, e.g. "Hasselblad
   Engine 0.4.2 (d6d4f09)": the version, and the last commit that touched
   the engine's code ("-modified" with a hash when built from uncommitted
   changes). The camera's firmware moves to `CameraFirmware`.

## HB Film

Each film ships as a `.cube` look (an RGB table the app applies after the
tone controls) plus XMP presets that choose the look and set the film's
grain, calibrated to a 6x6 negative (a 35mm variant and Off are presets
too). Color films are baked through [spektrafilm]'s spectral simulation
(run separately at bake time; its profiles and the LUTs derived from them
are CC BY-SA 4.0, credited in every cube). Black and white films are
modelled here from the manufacturers' datasheets: digitised characteristic
curves printed onto a soft-clipped paper curve, with a channel mix from
the published spectral sensitivities. Every cube first inverts the base
profile's DNG default tone curve (via the exact inverse of the PV2012
operator) and simulates the film on the recovered scene. Color prints
already carry a full display contrast, so they are shown as they are,
relative to paper white, exposed so mid grey lands where the base
rendering puts it; black and white prints are modelled scene-proportional
and go back through the base curve. Loading a film keeps the photo's
exposure: mid grey is gated within ±0.15 stop, and the color films' mean
from 3 stops under mid grey to 2 over within ±0.6.

[spektrafilm]: https://github.com/andreavolpato/spektrafilm

The **Film Magazine** window (the extension's *Film Magazine* command, or
`hb-engine-ext --film-window`) is laid out like a darkroom: your photo
large, with its current edit, on a neutral stage (sharpened to 2048 px on
demand; a divider wipes to the rendering without film, holding Space
shows it whole), a filmstrip of every film along the bottom in the style
of a developed strip of 120 — each group on its own film base, edge
lettering and all, resizable by its top edge — and an inspector opening
on the film's box-end badge (the maker's actual mark — Kodak, Fujifilm,
Ilford, public-domain vectors, still their trademarks; see
[licenses/BRAND-ASSETS.md](licenses/BRAND-ASSETS.md)), its character,
datasheet facts and tone response, drawn in the film's own accent,
morphing from film to film, and marking the tone under the pointer as
scene stops. `G` opens a contact sheet of every film at once, with
browse filters (color negative, slide, B&W, favorites — `F` marks one).

The film controls: **Rate at** is an EI dial in third stops (±2) that
reads and sets the photo's own global Exposure through the app, guarded
against stale edits and undoable like any edit; **Strength** loads the
look at 25, 50, 75 or 100% (shipped as presets in their own group, "HB
Film Strength"; previews blend live and the sharpened preview renders
the exact amount, measured within 1/255 of the app's own render);
**Filter** picks a B&W film's contrast filter as the glass itself;
**Grain** switches Off / 6x6 / 35mm and now shows in the sharpened
preview; and `C` pins the current film to the wipe's left side, so the
divider compares film against film instead of against the bare
rendering. Left and Right change film (following the browse filter),
Enter (or the Load button, or a double-click on a frame) loads one onto
the open photo. The window talks to the app over the local control
socket, so **Preferences > General > Scripting > Allow local scripts
and applications** must be on, and the app must restart once after the
films are installed (the window walks you through both). Loading a film
is an ordinary preset application: everything stays editable, the
Profile `Amount` slider scales the look, and the **No Film** preset
takes it off again (measured pixel-identical to the base rendering).
Strip height, view, favorites and the control choices persist in the
extension's data folder.

```sh
./tools/film-bake/setup.sh                   # once: pinned spektrafilm env
./target/release/hb film bake --out assets/film
./target/release/hb film presets             # regenerate presets + manifest from baked cubes
./target/release/hb film check --out eval/out/film   # against the installed app
./target/release/hb film install             # presets + looks, then restart the app
./extension/package.sh                       # the .rmext with the assets inside
```

These are simulations from published data, not measurements of scanned
film; the window labels every estimated figure. The measured agreement
between the baked looks, the simulation and the installed app is in
[eval/report.md](eval/report.md#hb-film-the-film-looks-phase-7).

## Layout

- `crates/hb-color` — CIE math, CIEDE2000, DNG-style profiles, fitting,
  looks, image metrics (MTF50, false color, zipper).
- `crates/hb-engine` — the pipeline: decode adapter, calibration,
  demosaics, suppression, highlights, shading, DNG writer, GPU port.
- `crates/hb-film` — the film stocks: datasheet data (`data/films.toml`),
  the display-to-scene correction, the B&W model, cube/preset writers,
  grain calibration, the probe chart.
- `crates/hb-cli` — `hb`: `convert`, `inspect`, the evaluation harness
  (`truth`, `synth`, `appcheck`, `clipcheck`, `parity`, `bench`,
  `flatfield`) and `film bake|check|install`.
- `extension/` — the RAWmakase extension (stage 1), including the Film
  Magazine window (`--film-window`).
- `tools/film-bake/` — the pinned spektrafilm environment and the Python
  shim the bake runs (GPL-3.0, a separate process, never linked).
- `assets/film/` — the baked looks, presets, references and manifest
  (regenerate with `hb film bake`).
- `upstream/` *(untracked)* — the RAWmakase fork checkout carrying the
  stage-2 branch.
- `eval/` — report, probe outputs; RAW samples download into `eval/data/`.

## Quick start

```sh
cargo test                       # 49 tests, incl. DNG round trips through rawmakase-raw
cargo build --release
./target/release/hb inspect eval/data/x1d.3FR
./target/release/hb convert eval/data/x1d.3FR --out out.dng --gpu
./target/release/hb appcheck eval/data/x1d2.fff --out eval/out/appcheck
```

Sample files (CC0, raw.pixls.us):

```sh
mkdir -p eval/data && cd eval/data
curl -L -o x1d.3FR  "https://raw.pixls.us/getfile.php/2058/nice/Hasselblad%20-%20X1D%20-%2016bit%20(4:3).3FR"
curl -L -o x1d2.fff "https://raw.pixls.us/getfile.php/3874/nice/Hasselblad%20-%20X1D%20II%2050C%20-%2016bit%20(4:3).fff"
```

Extension build and install: see the stage-1 section of
[eval/report.md](eval/report.md).

## License

MIT. Decoding links `rawmakase-raw` (MIT). The RCD demosaic is a
clean-room implementation from the published method description; no GPL
source was consulted. The ACR3 default tone table is Adobe's, used under
[licenses/Adobe-DNG-SDK.txt](licenses/Adobe-DNG-SDK.txt). The baked color
film cubes are derivatives of spektrafilm's CC BY-SA 4.0 profiles
([assets/film/LICENSES.md](assets/film/LICENSES.md)); spektrafilm itself
(GPL-3.0) only runs as a separate program at bake time. Hasselblad and
HNCS are trademarks of their owners, and the film names (Portra, Tri-X,
Velvia and the rest) of theirs; the looks are simulations named after what
they simulate, and every surface that shows them says so. The Film
Magazine window bundles the makers' wordmarks (public-domain vector
files; still trademarks) and the Barlow Semi Condensed type (SIL OFL) —
sources and the nominative-use note in
[licenses/BRAND-ASSETS.md](licenses/BRAND-ASSETS.md). This project is
affiliated with none of Hasselblad, RAWmakase, Kodak, Fujifilm or Ilford.
