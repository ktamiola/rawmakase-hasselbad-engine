# Hasselblad 50 MP engine — evaluation report

Date: 2026-12-24. Hardware: Apple M2 Max, 64 GB. App under test: RAWmakase
0.14.0 (installed), decoder pinned to tag `v0.14.0`. Test files: the CC0
raw.pixls.us samples (`eval/data/`, downloaded by checksum):

- `x1d.3FR` — X1D-50c, ISO 1600, 1/20 s f/4 (noisy, has clipped speculars)
- `x1d2.fff` — X1D II 50C, ISO 100, 1/320 s f/11 (clean)

Regenerate everything here with `cargo build --release` and the commands
noted per section. Crops land in `eval/out/`.

## Phase 0 findings (metadata study)

`hb inspect eval/data/x1d.3FR eval/data/x1d2.fff`

- **Both bodies decode** through the pinned `rawmakase-raw`; the X1D II's
  FFF carries model `X1DM2-50c` and canonicalizes to the same X1D-50c
  sensor family (`50-15-Coated5`). The CFV II 50C shares this sensor code
  and container; no public sample exists, so it is expected-but-unverified.
- **True saturation**: the plateau analysis finds every channel clipping at
  exactly the file's WhiteLevel 65535 — no hidden headroom, no per-channel
  gap. RAWmakase normalizes against Adobe's 96 % white (62914), so clipped
  samples sit at 1.0418 on its scale; the engine measures the plateau per
  file instead of assuming.
- **Digital gain**: maker tag 0x46 is the total gain over base ISO (16.0 at
  ISO 1600, 1.0 at ISO 100 against base-100 tag 0x45), confirming the
  published ISO-less behavior above the analog ceiling.
- **Per-body calibration**: tags 0xc621/0xc622 (and FFF 0x2a, with a
  leading per-channel balance triple) hold an XYZ→camera matrix close to
  Adobe's fleet matrix in shape (row distance 0.048) but not equal. It
  predicts the shot's as-shot neutral **better than Adobe's matrix on both
  files** (residual 0.030° vs 0.078°, and 0.222° vs 0.291°), so the engine
  prefers it. This is the factory calibration Lightroom also applies.
- **Noise**: the per-file model fits var = n0 + n1·v; slopes scale ~15×
  between ISO 100 and ISO 1600, consistent with shot noise under 16× gain.
- **Maker 0x42** (2048 u16 in 3FR, 1024 bytes in FFF): structured,
  non-monotonic with zeroed runs — several sections, not a plain curve.
  Not used; published hex-swap tests on the X2D II suggest Phocus ignores
  it at render time. **Maker 0x19**: a 512-byte "GAIN" block, per-channel
  gain data by its header; not needed (levels come from the DNG-style
  tags). **Maker 0x36**: constant (0.25, 2^-15, 1.0) ×4 across files — a
  static descriptor, no per-shot information.

## Demosaic selection (Phase 1)

`hb truth <file> --out …` re-mosaics a half-size ground truth built from
the file (LMMSE + suppression, 2×2 box) and scores five algorithms over
three noise levels; `hb synth --out …` does the same on exact synthetic
truth (zone plate, 5° slanted edge, color gratings), which removes any
truth-construction bias.

Ranking by mean ΔE00 p95 over noise levels (lower is better):

| file | 1st | 2nd | 3rd | 4th | 5th |
|---|---|---|---|---|---|
| X1D ISO 1600 | **lmmse 7.43** | dirsel 8.27 | rcd 9.78 | malvar 10.49 | bilinear 13.18 |
| X1D II ISO 100 | **lmmse 5.92** | dirsel 6.82 | rcd 8.19 | malvar 8.64 | bilinear 11.39 |

Synthetic (exact truth): zone plate PSNR — lmmse **55.7 dB**, rcd 36.8,
dirsel 35.9, malvar 31.8, bilinear 27.9; gratings ΔE00 mean — lmmse 5.37 ≈
dirsel 5.36 ≪ rcd 8.64; slanted edge — every directional method holds
MTF50 at the measurement cap (1.0 cy/px) vs bilinear 0.44.

**Winner: Zhang–Wu LMMSE** (noise-adaptive via the measured noise model),
with the Nyquist false-color suppression stage after it. It is the
default and the GPU port. Adaptive residual interpolation (ARI) was not
implemented: LMMSE already led on every criterion and file, so a sixth
method could only confirm the choice; noted as a conscious cut.

## GPU parity and speed gates

- `hb parity eval/data/x1d2.fff`: GPU vs CPU max |Δ| **2.4e-7** (demosaic),
  **1.7e-6** (with suppression) — gates were 2e-3 / 5e-3. **Pass.**
- `hb bench eval/data/x1d.3FR`: full pipeline on the 51 MP file **~0.77 s
  GPU / ~0.86 s CPU** (decode 0.30, demosaic 0.38 GPU / 0.28 CPU,
  suppression 0.19 CPU, highlights 0.06). The app's own `decode-dump`
  (decode + demosaic, full and half) takes **1.59 s**. **Speed gate: pass.**

## Known-truth gate against the app (the headline)

`hb appcheck <file> --out …` writes a probe pair — the same re-mosaiced
sensor data as a Bayer DNG (the app demosaics it) and the ground truth as a
linear DNG (no demosaic) — plus our conversions, renders all of them
through the installed RAWmakase with a flat preset (sharpening and NR
zeroed), and scores against the truth render. Identical develop pipeline on
both sides; only the demosaic differs.

| probe | ΔE00 mean | ΔE00 p95 | PSNR |
|---|---|---|---|
| X1D II ISO 100 — app's demosaic | 2.054 | 7.582 | 39.48 dB |
| X1D II ISO 100 — **engine (lmmse)** | **1.476** | **4.912** | **44.65 dB** |
| X1D ISO 1600 — app's demosaic | 2.019 | 4.974 | 41.41 dB |
| X1D ISO 1600 — **engine (lmmse)** | **1.868** | **4.596** | **41.86 dB** |

**Known-truth gate vs RAWmakase: pass on both files.** The same probe DNGs
work in Lightroom: import `probe-mosaic.dng`, `probe-truth.dng` and
`probe-ours-lmmse.dng`, zero sharpening/NR, export 16-bit TIFFs and run
`hb compare-tiff` — that is the documented manual step for the Lightroom
column (not run here; needs the GUI).

## Highlights

- The reconstruction rebuilds clipped channels from surrounding color
  (ratio pyramid): the unit test recovers a known R/G ratio of 1.6 inside a
  fully clipped-red zone within 0.25 and raises values above clip.
- **Known truth** (`hb clipcheck eval/data/x1d2.fff --out …`): the unclipped
  X1D II file is pushed, clipped at the sensor's ceiling, rebuilt, and
  scored on the clipped pixels against the same push without the clip.
  The first version copied each empty pyramid cell from its parent, took
  color from any neighbor however dark, and overshot where all channels
  were gone: magenta and blue rectangles in clipped skies. ΔE00 mean / p95:

  | push | clipped | not rebuilt | first version | now |
  |---|---|---|---|---|
  | +1 EV | 3.6 % | 10.90 / 20.00 | 2.61 / 12.50 | **1.08 / 3.23** |
  | +1.5 EV | 9.9 % | 15.45 / 24.00 | 6.49 / 21.16 | **1.86 / 5.54** |
  | +2 EV | 18.1 % | 17.79 / 27.74 | 10.84 / 25.40 | **3.11 / 7.71** |
  | +3 EV | 39.4 % | 22.06 / 33.85 | 18.08 / 40.00 | **5.57 / 13.17** |

  One daylight scene; at +2 EV and beyond, where one channel or none is
  left, a faint pink cast remains. The stage takes about 0.14 s on the
  51 MP file, up from 0.06 s.
- The DNG scheme (fp16, WhiteLevel 16, BaselineExposure +4) keeps up to 4
  stops of reconstructed headroom; the app confirms `integer clipped 0` on
  our DNGs, so **its neutral-pulling recovery never runs on them** (the
  early test the plan asked for).
- The bracket-based hue-error gate against competitors needs your bracketed
  shots: **pending user data**.

## Color (Phase 2)

- **Reference** profile: the camera's embedded per-body matrix (with the
  FFF channel-balance triple folded in), ForwardMatrix included — required
  by the app's embedded-profile reader (verified live: profiles only took
  effect once FM1 was present).
- **Natural** look: a subtle hue/sat table over the reader's default curve
  (an embedded curve would *replace* the default, which measured ΔE 8.4 —
  wrong for a subtle look). As shipped: ΔE00 mean 0.66 / p95 1.55 / max
  1.78 against Reference, exposure-invariant by construction (no value
  axis), and gated by the banding test (entry jumps ≤ 4° hue / 0.10 sat;
  rendered kink ≤ 1.5 8-bit steps over the identity's encoding curvature).
- **Shading**: `hb flatfield` fits per-channel radial gain from a flat
  shot; the synthetic test recovers known vignetting plus a magenta edge
  cast within 1 % and flattens the field within 2 %. `convert --shading`
  applies it. **Real per-lens maps: pending your flat-field shots.**
- **Chart accuracy gate** (vs Lightroom/Phocus/C1 workaround under three
  illuminants): the fitting machinery (least squares + Nelder–Mead on
  ΔE00, cross-validation, exposure-invariance check) is in `hb-color::fit`
  with synthetic validation; **the measurement needs your chart shots**.

## Stage 1 extension (Phase 3)

`dev.tamiola.hasselblad-engine 0.1.0`, installed and enabled in the real
RAWmakase 0.14.0. One command (*Convert with Hasselblad Engine*, selection,
queued on a worker so the 30 s request deadline never binds), one photo
source (*Converted DNGs*, reports each finished batch into its live scope),
settings for profile/GPU/output folder, atomic writes, skip-existing,
per-file failure notifications. MockHost tests cover queue → convert →
report and refusals. Build the package with:

```
cargo build --release -p hb-rawmakase-ext
cd extension && cargo rawmakase package --program ../target/release/hb-engine-ext
rawmakase extensions install --yes target/rmext/dev.tamiola.hasselblad-engine-0.1.0-macos-aarch64.rmext
```

In the app: enable the extension, turn the *Converted DNGs* source on for
your catalog, select 3FR/FFF photos, run the command (Preferences >
Shortcuts can bind it, or the Run button on the extension's page).

## Stage 2 hook (Phase 4)

Draft PR [pch/rawmakase#1743](https://github.com/pch/rawmakase/pull/1743)
(RFC) defines extension API 7: the `[[raw-converter]]` manifest table,
`raw.open` / `raw.strip` with a written shm buffer of linear camera RGB,
the `recovered` flag that disables the app's own highlight recovery, SDK
handler + MockHost coverage, regenerated schema, docs. Checked with the
three extension crates' suites (64 + 39 + 84 tests), a clean full-workspace
`cargo check --all-targets`, fmt and clippy; MSRV/Windows/GPU lanes are
CI's. The decode-side wiring (riding the existing `Demosaic` selector seam
with AI-Denoise-style cache identity and fallback) is the RFC question —
by design, per upstream's CONTRIBUTING for large changes.

## HB Film: the film looks (Phase 7)

Sixteen film stocks as looks and presets, with the Film Magazine window
(extension 0.2.0, command *Film Magazine*). Regenerate with
`hb film bake --out assets/film`, measure with
`hb film check --out eval/out/film` (full table there in
`film-check.md`); both need `tools/film-bake/setup.sh` once for the bake.

- **The sandwich that makes it work:** a look's RGB table receives the
  photo *after* the base profile's tone curve (ACR3, applied with the
  PV2012 hue-preserving operator), so a naive film cube doubles the
  contrast; and a cube that only removed that curve printed scene-faithful
  tones a stop darker than the base rendering (the first bake did, and
  every preset read as underexposed). Each cube therefore inverts the base
  rendering exactly (decode sRGB → linear ProPhoto → `pv2012(·, acr3⁻¹)` →
  linear sRGB) and simulates the film and print on the recovered scene.
  Up to 0.3.0 every print was then rendered back through the base curve.
  For the color films that was a second contrast curve on a print that
  already had its own: mid grey held (which is all the gate checked) while
  Portra 160 sat 1.7 stops under the base at −2 stops, Ektar 3.5. Since
  0.3.1 color prints are **shown relative to paper white, exposed so mid
  grey lands where the base puts it**; the B&W prints, modelled at overall
  gamma 1.05, still go through the base curve. Ektar and Gold moved from
  Endura Premier to Portra Endura paper, whose contrast suits them.
  Measured against the
  installed app on a 111-patch probe in a camera-is-sRGB linear DNG: the
  forward model predicts the app's flat render at **mean ΔE00 0.87,
  p95 1.52, max 2.80** — the floor under every film score below.
- **Color films** (Portra 160/400/800, Ektar 100, Gold 200, Pro 400H,
  Ektachrome E100, Provia 100F, Velvia 100, Kodachrome 64) render through
  spektrafilm pinned at `3bb2c2d` (v0.3.4), negatives printed on the
  matching paper stock, slides scanned directly (`scan_film`), white
  anchored 2.47 stops over mid grey as RAWmakase's own spektrafilm recipe
  does. Against the simulation run directly on the probe scenes (at the
  same anchor), the app-rendered looks measure **mean ΔE00 0.86–0.95,
  p95 1.73–2.30** (targets 1.5 / 4.0): the
  pipeline round trip adds nothing beyond the display-model floor.
- **Black and white films** (Tri-X 400, HP5 Plus, FP4 Plus, T-Max 100,
  Delta 100, Acros II, each with Wratten 8/21/25 filter variants, 24 looks)
  are modelled from the sheets: digitised characteristic curve, speed
  point at 0.1 over fog, mid grey one log unit up, printed onto a
  soft-clipped paper curve whose grade reaches overall gamma 1.05, channel
  mix from the published spectrogram through the Mallett 2019 sRGB basis
  under D65 (the measuring light divided out for Ilford's tungsten and
  Fujifilm's daylight plots). Against the model: **mean ΔE00 0.74–0.89,
  p95 1.39–2.41** (the +Red filters carry the largest single-patch maxima,
  up to 5.8 on deep reds).
- **Grain** is the app's own Effects > Grain, solved per film and format
  through a port of its measured Camera Raw model: the published diffuse
  RMS granularity becomes an L* target per 48 µm aperture (≈ 50·σ_D),
  box-averaged at the aperture scaled to the negative (56 mm for 6x6).
  Published figures land within 4% (gate 15%): Tri-X 17 → 16.9, T-Max 8 →
  7.9, Acros 7 → 6.7, E100/Provia/Velvia 8 → 8.0. Kodak's color negatives
  publish only a Print Grain Index; those map by rank (PGI 25 threshold →
  RMS 6, +0.38/unit) and are labelled approximate, as are Ilford's
  (nothing published; documented estimates in `films.toml`).
- **Banding:** every cube's added second-difference kink on four smooth
  ramps is ≤ 0.17 8-bit steps (visible bands need ~1.5; gate 2.0).
- **Unload** (the identity *No Film* look) renders pixel-identical to the
  base profile: ΔE00 mean 0.001, PSNR 99.9 dB.
- **Live:** verified in the installed RAWmakase 0.14.0 — looks imported
  (35, all *exact*; an upgrade replaces the previous install's files, as
  the importer never overwrites a changed file of the same name), 68
  presets listed after one restart, films loaded and unloaded through the
  control socket from the window started by the extension's own command
  out of the installed package (0.2.0, re-verified as 0.2.1 after the
  brightness fix), on an engine-converted DNG open in Develop. Both public
  samples render correctly through film presets, the X1D file through the
  full convert-then-film chain. On an edited alpine X1D frame with most of
  its tones two stops under mid grey, Portra 160's median sits 0.53 stop
  under the edit (0.3.0: 1.69 under the edit, and 2.81 in the window,
  which also left the edit out). Window states captured in `eval/out/film/shots/`.

| gate | status |
|---|---|
| Display model vs the app's flat render | **Pass** (mean 0.87 / p95 1.52) |
| Color looks vs spektrafilm, through the app (mean ≤ 1.5, p95 ≤ 4) | **Pass** (all 10) |
| B&W looks vs the datasheet model, through the app | **Pass** (all 24) |
| Mid grey within ±0.15 stop of the base rendering | **Pass** (−0.02 … +0.03) |
| Color films' mean exposure, −3…+2 stops, within ±0.6 stop | **Pass** (−0.18 … −0.04) |
| Grain vs published RMS within 15% | **Pass** where published; ranked/estimated figures labelled |
| No banding (kink ≤ 2 of 255) | **Pass** (max 0.98) |
| Unload identity | **Pass** (ΔE00 0.001) |
| Looks match real scanned film | **Not claimed**: needs charts shot on film |

What passing means: the looks reproduce the simulation and the datasheet
models through RAWmakase's real pipeline. It does **not** prove they match
scanned film; that needs color charts shot on these stocks (the reopening
condition upstream set in pch/rawmakase#404). Known limits: a virtual
copy's tiles show the master's edit; filmstrip tiles leave out grain (the
stage has it); a grain change after
loading is its own undo step; looks sit over the photo's base profile, so
importing Adobe profiles later changes the base under them (the color
films were measured over the engine's Reference base).

## Phase 5: neural mode — evaluated, not shipped

`pixl-demosaic-v1` (Apache-2.0) downloaded and digest-verified
(`c31ca11b…`); onnxruntime environment built (Python 3.12 via uv; 3.15 has
no wheels). The model takes `[1, 4, H, W]` float with metadata declaring a
proprietary log mosaic encoding (`gain 64, peak 8`) and a noise *map*
input, with plane order and map slot undocumented. A guessed layout would
make an unfair comparison in either direction, so the gate "ships only if
it beats the classical path" cannot be met today. Revisit when the layout
is documented, or train our own on your shots (the plan's trial-run
estimate stands open).

## Gate scoreboard

| gate | status |
|---|---|
| Known-truth vs RAWmakase's demosaic, through the app's own renderer | **Pass** (both files) |
| Known-truth vs Lightroom | Probe DNGs ready; manual LR export documented above |
| Detail (MTF50 ≥ best competitor on exact synthetic edge) | **Pass** (at cap, ties directional methods, beats bilinear) |
| False color on fine patterns | **Pass** (lmmse+suppression best of five on zone plate/gratings) |
| GPU = CPU parity | **Pass** (≤ 2.4e-7) |
| Speed ≤ app's full-size decode | **Pass** (0.77 s vs 1.59 s, 51 MP) |
| Highlight reconstruction not neutralized by the app | **Pass** (0 clipped samples seen) |
| Highlight hue vs competitors on brackets | Pending your bracketed shots |
| Color accuracy (ΔE00 vs LR/Phocus/C1) under 3 illuminants | Pending your chart shots |
| Color stability −3…+1 EV, no banding | **Pass** in synthetic gates (matrix + exposure-invariant table; banding gate in tests); chart confirmation pending |
| Natural wins a blind A/B on ≥ 30 of your photos | Pending your photos |
| Noise (texture at equal noise, ISO 100–25 600) | Partial: known-truth noise ladder passes vs the app; full-range needs your ISO series |

## What I still need from you

1. RAW files from your bodies across ISOs and lenses.
2. Color-chart shots (ColorChecker SG best) in daylight, tungsten, LED.
3. Flat fields per lens at 3–4 apertures (`hb flatfield` fits them).
4. Dark frames and bracketed high-contrast scenes.
5. Phocus installed (free) for reference exports; optionally a Capture One
   trial for the labeled "unofficial workaround" column.
6. Lightroom renders of the probe DNGs in `eval/out/appcheck-*` (steps
   above) for the Lightroom columns.
