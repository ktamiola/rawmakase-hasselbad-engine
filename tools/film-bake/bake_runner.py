"""The bake's Python side: runs spektrafilm (GPL-3.0, this process only;
nothing of it links into the Rust side) and the spectral weight integral.

Jobs come as JSON from `hb film bake`:

- kind "simulate": scene-linear sRGB float32 triples in, the film
  simulation's linear sRGB out, deterministic per-pixel (lut_mode), the
  same anchoring as spektrafilm's own LUT creator (input gain placing
  encoded white `stops_above_midgray` over 0.18).
- kind "bw_weights": a film's digitised spectral sensitivity to RGB channel
  weights under D65 through the Mallett 2019 sRGB basis, for each contrast
  filter cut-on.

The last stdout line is a JSON reply.
"""

import json
import sys

import numpy as np


def simulate(job):
    from spektrafilm.runtime.params_builder import digest_params, init_params
    from spektrafilm.runtime.pipeline import SimulationPipeline

    data = np.fromfile(job["input"], dtype=np.float32).reshape(-1, 3)
    n = data.shape[0]
    width = 256
    height = (n + width - 1) // width
    img = np.zeros((height * width, 3), np.float32)
    img[:n] = data
    img = img.reshape(height, width, 3)

    params = init_params(
        film_profile=job["film"],
        print_profile=job.get("print") or "kodak_portra_endura",
    )
    params.debug.lut_mode = True
    params.io.input_color_space = "sRGB"
    params.io.output_color_space = "sRGB"
    params.io.input_cctf_decoding = False
    params.io.output_cctf_encoding = False
    params.io.scan_film = bool(job.get("scan_film"))
    params = digest_params(params)
    out = SimulationPipeline(params).process(img * np.float32(job["gain"]))
    out = np.asarray(out, np.float32).reshape(-1, 3)[:n]
    out.tofile(job["output"])
    return {"ok": True, "count": int(n)}


def bw_weights(job):
    import colour

    shape = colour.SpectralShape(380, 730, 5)
    wl = shape.wavelengths
    sens = np.array(job["sensitivity"], dtype=float)
    s = np.interp(wl, sens[:, 0], sens[:, 1], left=0.0, right=0.0)
    if job["scale"] == "log":
        s = np.power(10.0, s - s.max())
    s = np.clip(s, 0.0, None)

    # The published spectrogram shows the film's response to its measuring
    # light; divide that light out for the film's own sensitivity.
    under = job["measured_under"]
    if under == "tungsten-2850":
        light = colour.sd_blackbody(2850, shape).values
        s = s / np.clip(light / light.max(), 1e-3, None)
    elif under == "daylight-5400":
        d55 = colour.SDS_ILLUMINANTS["D55"].copy().align(shape).values
        s = s / np.clip(d55 / d55.max(), 1e-3, None)
    # equal-energy needs nothing.

    d65 = colour.SDS_ILLUMINANTS["D65"].copy().align(shape).values
    basis = colour.recovery.MSDS_BASIS_FUNCTIONS_sRGB_MALLETT2019.copy().align(shape)
    b = basis.values  # (wavelengths, 3)

    weights = []
    for cut in job["cut_ons"]:
        if cut is None:
            t = np.ones_like(wl, dtype=float)
        else:
            t = 1.0 / (1.0 + np.exp(-(wl - float(cut)) / 8.0))
        w = np.array(
            [np.sum(s * t * d65 * b[:, c]) for c in range(3)],
            dtype=float,
        )
        w = np.clip(w, 0.0, None)
        w = w / max(w.sum(), 1e-9)
        weights.append([float(v) for v in w])
    return {"ok": True, "weights": weights}


def main():
    with open(sys.argv[1]) as f:
        job = json.load(f)
    if job["kind"] == "simulate":
        reply = simulate(job)
    elif job["kind"] == "bw_weights":
        reply = bw_weights(job)
    else:
        raise SystemExit(f"unknown job kind {job['kind']!r}")
    print(json.dumps(reply))


if __name__ == "__main__":
    main()
