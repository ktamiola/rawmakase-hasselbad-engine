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

## Layout

- `crates/hb-color` — CIE math, CIEDE2000, DNG-style profiles, fitting,
  looks, image metrics (MTF50, false color, zipper).
- `crates/hb-engine` — the pipeline: decode adapter, calibration,
  demosaics, suppression, highlights, shading, DNG writer, GPU port.
- `crates/hb-cli` — `hb`: `convert`, `inspect`, and the evaluation harness
  (`truth`, `synth`, `appcheck`, `clipcheck`, `parity`, `bench`,
  `flatfield`).
- `extension/` — the RAWmakase extension (stage 1).
- `upstream/` *(untracked)* — the RAWmakase fork checkout carrying the
  stage-2 branch.
- `eval/` — report, probe outputs; RAW samples download into `eval/data/`.

## Quick start

```sh
cargo test                       # 34 tests, incl. DNG round trips through rawmakase-raw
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
source was consulted. Hasselblad and HNCS are trademarks of their owners;
this project is affiliated with neither Hasselblad nor RAWmakase.
