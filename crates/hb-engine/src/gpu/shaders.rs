//! WGSL for the ported pipeline: the evaluation's winner (Zhang–Wu LMMSE)
//! plus false-color suppression, mirroring `demosaic::lmmse`,
//! `demosaic::fill_rb_from_green` and `falsecolor::suppress` arithmetic
//! step for step. The CPU is the reference in parity tests.

pub const LMMSE_WGSL: &str = r#"
struct Params {
    width: u32,
    height: u32,
    cfa0: u32,
    cfa1: u32,
    cfa2: u32,
    cfa3: u32,
    suppress: f32,
    noise_n0: f32,
    noise_n1: f32,
    sup_n0: f32,
    sup_n1: f32,
    pad1: u32,
};

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> mosaic: array<f32>;
@group(0) @binding(2) var<storage, read_write> dh_or_k: array<f32>;
@group(0) @binding(3) var<storage, read_write> dv: array<f32>;
@group(0) @binding(4) var<storage, read_write> gh: array<f32>;
@group(0) @binding(5) var<storage, read_write> gv: array<f32>;
@group(0) @binding(6) var<storage, read_write> green: array<f32>;
@group(0) @binding(7) var<storage, read_write> rgb_src: array<vec4<f32>>;
@group(0) @binding(8) var<storage, read_write> rgb_dst: array<vec4<f32>>;

fn mirror_i(v: i32, n: i32) -> i32 {
    var x = v;
    if (x < 0) { x = -x; }
    if (x >= n) { x = 2 * n - 2 - x; }
    return x;
}

fn at(buf_index: u32, x: i32, y: i32) -> f32 {
    let xi = u32(mirror_i(x, i32(p.width)));
    let yi = u32(mirror_i(y, i32(p.height)));
    let i = yi * p.width + xi;
    switch buf_index {
        case 0u: { return mosaic[i]; }
        case 1u: { return dh_or_k[i]; }
        case 2u: { return dv[i]; }
        case 3u: { return gh[i]; }
        case 4u: { return gv[i]; }
        default: { return green[i]; }
    }
}

fn cfa_color(x: u32, y: u32) -> u32 {
    let i = (y & 1u) * 2u + (x & 1u);
    if (i == 0u) { return p.cfa0; }
    if (i == 1u) { return p.cfa1; }
    if (i == 2u) { return p.cfa2; }
    return p.cfa3;
}

fn diff5(a: f32, b: f32, c: f32, d: f32, e: f32, green_site: bool) -> f32 {
    let v = (-a + 2.0 * b - 2.0 * c + 2.0 * d - e) * 0.25;
    return select(v, -v, green_site);
}

// Pass 1: directional difference estimates.
@compute @workgroup_size(16, 16)
fn prep_pass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.width || id.y >= p.height) { return; }
    let x = i32(id.x);
    let y = i32(id.y);
    let g = cfa_color(id.x, id.y) == 1u;
    let i = id.y * p.width + id.x;
    dh_or_k[i] = diff5(at(0u, x - 2, y), at(0u, x - 1, y), at(0u, x, y),
                       at(0u, x + 1, y), at(0u, x + 2, y), g);
    dv[i] = diff5(at(0u, x, y - 2), at(0u, x, y - 1), at(0u, x, y),
                  at(0u, x, y + 1), at(0u, x, y + 2), g);
}

const SMOOTH = array<f32, 9>(0.0125, 0.045, 0.1125, 0.18, 0.30, 0.18, 0.1125, 0.045, 0.0125);

// Pass 2: 9-tap smoothing of each directional difference.
@compute @workgroup_size(16, 16)
fn smooth_pass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.width || id.y >= p.height) { return; }
    let x = i32(id.x);
    let y = i32(id.y);
    var sh = 0.0;
    var sv = 0.0;
    for (var k = 0; k < 9; k++) {
        sh += SMOOTH[k] * at(1u, x + k - 4, y);
        sv += SMOOTH[k] * at(2u, x, y + k - 4);
    }
    let i = id.y * p.width + id.x;
    gh[i] = sh;
    gv[i] = sv;
}

// Pass 3: LMMSE refinement, fusion, green.
@compute @workgroup_size(16, 16)
fn green_pass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.width || id.y >= p.height) { return; }
    let x = i32(id.x);
    let y = i32(id.y);
    let v = mosaic[id.y * p.width + id.x];
    if (cfa_color(id.x, id.y) == 1u) {
        green[id.y * p.width + id.x] = v;
        return;
    }
    let level = max(v, 0.0);
    let sigma2 = 1.75 * (p.noise_n0 + p.noise_n1 * level) + 1e-9;

    var eh = 0.0; var err_h = 0.0;
    var ev = 0.0; var err_v = 0.0;
    for (var dir = 0u; dir < 2u; dir++) {
        let raw_buf = 1u + dir;    // dh, dv
        let smooth_buf = 3u + dir; // gh, gv
        var mean = 0.0;
        for (var k = -4; k <= 4; k++) {
            if (dir == 0u) { mean += at(smooth_buf, x + k, y); }
            else { mean += at(smooth_buf, x, y + k); }
        }
        mean = mean / 9.0;
        var var_s = 0.0;
        var var_n = 0.0;
        for (var k = -4; k <= 4; k++) {
            var s = 0.0; var r = 0.0;
            if (dir == 0u) {
                s = at(smooth_buf, x + k, y);
                r = at(raw_buf, x + k, y);
            } else {
                s = at(smooth_buf, x, y + k);
                r = at(raw_buf, x, y + k);
            }
            let ds = s - mean;
            var_s += ds * ds;
            let dr = r - s;
            var_n += dr * dr;
        }
        var_s = var_s / 9.0;
        var_n = var_n / 9.0 + sigma2;
        let here_s = at(smooth_buf, x, y);
        let here_r = at(raw_buf, x, y);
        let shrink = var_s / (var_s + var_n);
        let est = here_s + shrink * (here_r - here_s);
        let err = var_s * var_n / (var_s + var_n) + 1e-10;
        if (dir == 0u) { eh = est; err_h = err; }
        else { ev = est; err_v = err; }
    }
    let d = (eh * err_v + ev * err_h) / (err_h + err_v);
    green[id.y * p.width + id.x] = v + d;
}

// (R−G, B−G) at a chroma site, exactly as the CPU's first fill pass.
fn full_at_chroma(x: i32, y: i32) -> vec2<f32> {
    let xi = u32(mirror_i(x, i32(p.width)));
    let yi = u32(mirror_i(y, i32(p.height)));
    let own = cfa_color(xi, yi);
    let own_d = at(0u, x, y) - at(5u, x, y);
    // The other chroma from the diagonals.
    let d_nw = at(0u, x - 1, y - 1) - at(5u, x - 1, y - 1);
    let d_se = at(0u, x + 1, y + 1) - at(5u, x + 1, y + 1);
    let d_ne = at(0u, x + 1, y - 1) - at(5u, x + 1, y - 1);
    let d_sw = at(0u, x - 1, y + 1) - at(5u, x - 1, y + 1);
    let gp = abs(at(5u, x - 1, y - 1) - at(5u, x + 1, y + 1));
    let gq = abs(at(5u, x + 1, y - 1) - at(5u, x - 1, y + 1));
    let wp = 1.0 / (1e-4 + gq * gq);
    let wq = 1.0 / (1e-4 + gp * gp);
    let pd = 0.5 * (d_nw + d_se);
    let qd = 0.5 * (d_ne + d_sw);
    let other_d = (pd * wq + qd * wp) / (wp + wq);
    if (own == 0u) { return vec2<f32>(own_d, other_d); }
    return vec2<f32>(other_d, own_d);
}

// Pass 4: red and blue, as the CPU's second fill pass.
@compute @workgroup_size(16, 16)
fn chroma_pass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.width || id.y >= p.height) { return; }
    let x = i32(id.x);
    let y = i32(id.y);
    let g = green[id.y * p.width + id.x];
    let c = cfa_color(id.x, id.y);
    var outv = vec4<f32>(0.0, g, 0.0, 1.0);
    if (c == 1u) {
        let l = full_at_chroma(x - 1, y);
        let r = full_at_chroma(x + 1, y);
        let u = full_at_chroma(x, y - 1);
        let d = full_at_chroma(x, y + 1);
        let ghh = abs(at(5u, x - 1, y) - at(5u, x + 1, y));
        let gvv = abs(at(5u, x, y - 1) - at(5u, x, y + 1));
        let wh = 1.0 / (1e-4 + ghh * ghh);
        let wv = 1.0 / (1e-4 + gvv * gvv);
        outv.g = mosaic[id.y * p.width + id.x];
        let hv = 0.5 * (l + r);
        let vv = 0.5 * (u + d);
        let dd = (hv * wh + vv * wv) / (wh + wv);
        outv.r = g + dd.x;
        outv.b = g + dd.y;
    } else {
        let f = full_at_chroma(x, y);
        outv.r = g + f.x;
        outv.b = g + f.y;
        if (c == 0u) { outv.r = mosaic[id.y * p.width + id.x]; }
        else { outv.b = mosaic[id.y * p.width + id.x]; }
    }
    rgb_src[id.y * p.width + id.x] = outv;
}

// Pass 5: the suppression detector (written over the dead dh buffer),
// matching falsecolor::suppress's blurred detector.
fn raw_t(x: i32, y: i32) -> f32 {
    let c = at(5u, x, y);
    var m3 = 0.0;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            m3 += at(5u, x + dx, y + dy);
        }
    }
    m3 = m3 / 9.0;
    var m7 = 0.0;
    for (var dy = -3; dy <= 3; dy += 2) {
        for (var dx = -3; dx <= 3; dx += 2) {
            m7 += at(5u, x + dx, y + dy);
        }
    }
    m7 = m7 / 16.0;
    let hf = abs(c - m3) + 0.5 * abs(m3 - m7);
    let sigma = sqrt(p.sup_n0 + p.sup_n1 * max(m7, 0.0));
    let level = abs(m7) + 0.01;
    let t0 = max(0.05 * level, 3.0 * sigma);
    return clamp((hf - t0) / t0, 0.0, 1.0) * min(p.suppress, 1.0);
}

@compute @workgroup_size(16, 16)
fn detect_pass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.width || id.y >= p.height) { return; }
    let x = i32(id.x);
    let y = i32(id.y);
    var s = 0.0;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            s += raw_t(x + dx, y + dy);
        }
    }
    dh_or_k[id.y * p.width + id.x] = s / 9.0;
}

fn src_at(x: i32, y: i32) -> vec4<f32> {
    let xi = u32(mirror_i(x, i32(p.width)));
    let yi = u32(mirror_i(y, i32(p.height)));
    return rgb_src[yi * p.width + xi];
}

// Pass 6 (three times, ping-pong): chroma box averaging under the detector.
@compute @workgroup_size(16, 16)
fn suppress_pass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.width || id.y >= p.height) { return; }
    let i = id.y * p.width + id.x;
    let center = rgb_src[i];
    let k = dh_or_k[i];
    if (k <= 1e-3) {
        rgb_dst[i] = center;
        return;
    }
    let x = i32(id.x);
    let y = i32(id.y);
    var cr = 0.0;
    var cb = 0.0;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let q = src_at(x + dx, y + dy);
            cr += q.r - q.g;
            cb += q.b - q.g;
        }
    }
    let g = center.g;
    var outv = center;
    outv.r += k * (g + cr / 9.0 - outv.r);
    outv.b += k * (g + cb / 9.0 - outv.b);
    rgb_dst[i] = outv;
}
"#;
