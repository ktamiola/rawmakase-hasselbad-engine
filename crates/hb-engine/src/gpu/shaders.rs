//! WGSL for the ported pipeline. The algorithm mirrors
//! `demosaic::rcd` and `falsecolor::suppress` exactly; the CPU is the
//! reference in parity tests.

pub const RCD_WGSL: &str = r#"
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
    pass_extra: u32,
    pad0: u32,
    pad1: u32,
};

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> mosaic: array<f32>;
@group(0) @binding(2) var<storage, read_write> green: array<f32>;
@group(0) @binding(3) var<storage, read_write> rgb: array<vec4<f32>>;

fn mirror_i(v: i32, n: i32) -> i32 {
    var x = v;
    if (x < 0) { x = -x; }
    if (x >= n) { x = 2 * n - 2 - x; }
    return x;
}

fn m_at(x: i32, y: i32) -> f32 {
    let xi = mirror_i(x, i32(p.width));
    let yi = mirror_i(y, i32(p.height));
    return mosaic[u32(yi) * p.width + u32(xi)];
}

fn g_at(x: i32, y: i32) -> f32 {
    let xi = mirror_i(x, i32(p.width));
    let yi = mirror_i(y, i32(p.height));
    return green[u32(yi) * p.width + u32(xi)];
}

fn cfa_color(x: u32, y: u32) -> u32 {
    let i = (y & 1u) * 2u + (x & 1u);
    if (i == 0u) { return p.cfa0; }
    if (i == 1u) { return p.cfa1; }
    if (i == 2u) { return p.cfa2; }
    return p.cfa3;
}

// The 3x3 low-pass field, computed on the fly.
fn z_at(x: i32, y: i32) -> f32 {
    return (4.0 * m_at(x, y)
        + 2.0 * (m_at(x - 1, y) + m_at(x + 1, y) + m_at(x, y - 1) + m_at(x, y + 1))
        + m_at(x - 1, y - 1) + m_at(x + 1, y - 1) + m_at(x - 1, y + 1) + m_at(x + 1, y + 1))
        / 16.0;
}

fn grad_h(x: i32, y: i32) -> f32 {
    return abs(m_at(x - 1, y) - m_at(x + 1, y))
        + abs(2.0 * m_at(x, y) - m_at(x - 2, y) - m_at(x + 2, y));
}

fn grad_v(x: i32, y: i32) -> f32 {
    return abs(m_at(x, y - 1) - m_at(x, y + 1))
        + abs(2.0 * m_at(x, y) - m_at(x, y - 2) - m_at(x, y + 2));
}

@compute @workgroup_size(16, 16)
fn green_pass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.width || id.y >= p.height) { return; }
    let x = i32(id.x);
    let y = i32(id.y);
    let v = m_at(x, y);
    if (cfa_color(id.x, id.y) == 1u) {
        green[id.y * p.width + id.x] = v;
        return;
    }
    let gh = grad_h(x, y - 1) + 2.0 * grad_h(x, y) + grad_h(x, y + 1);
    let gv = grad_v(x - 1, y) + 2.0 * grad_v(x, y) + grad_v(x + 1, y);

    let z0 = z_at(x, y);
    var est: array<f32, 4>;
    var wgt: array<f32, 4>;
    // W, E, N, S
    for (var d = 0u; d < 4u; d++) {
        var dx = 0; var dy = 0;
        if (d == 0u) { dx = -1; } else if (d == 1u) { dx = 1; }
        else if (d == 2u) { dy = -1; } else { dy = 1; }
        let z2 = z_at(x + 2 * dx, y + 2 * dy);
        let ratio = clamp((z0 - z2) / max(z0 + z2, 1e-5), -0.6, 0.6);
        est[d] = m_at(x + dx, y + dy) * (1.0 + ratio);
        let dz = abs(z0 - z2);
        let dg = abs(m_at(x + dx, y + dy) - m_at(x - 3 * dx, y - 3 * dy));
        wgt[d] = 1.0 / (1e-5 + dz * dz + 0.25 * dg * dg);
    }
    let eh = (est[0] * wgt[0] + est[1] * wgt[1]) / (wgt[0] + wgt[1]);
    let ev = (est[2] * wgt[2] + est[3] * wgt[3]) / (wgt[2] + wgt[3]);
    let gh2 = gh * gh;
    let gv2 = gv * gv;
    let wv = gh2 / (gh2 + gv2 + 1e-12);
    var g = wv * ev + (1.0 - wv) * eh;
    let gw = m_at(x - 1, y);
    let ge = m_at(x + 1, y);
    let gn = m_at(x, y - 1);
    let gs = m_at(x, y + 1);
    let lo = min(min(gw, ge), min(gn, gs));
    let hi = max(max(gw, ge), max(gn, gs));
    let range = max(hi - lo, 1e-5);
    g = clamp(g, lo - 0.25 * range, hi + 0.25 * range);
    green[id.y * p.width + id.x] = g;
}

// (R−G, B−G) at a chroma site, from measured samples and finished green.
fn diff_at(x: i32, y: i32) -> vec2<f32> {
    let xi = mirror_i(x, i32(p.width));
    let yi = mirror_i(y, i32(p.height));
    let c = cfa_color(u32(xi), u32(yi));
    let d = m_at(xi, yi) - g_at(xi, yi);
    if (c == 0u) { return vec2<f32>(d, 0.0); }
    if (c == 2u) { return vec2<f32>(0.0, d); }
    return vec2<f32>(0.0, 0.0);
}

@compute @workgroup_size(16, 16)
fn chroma_pass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.width || id.y >= p.height) { return; }
    let x = i32(id.x);
    let y = i32(id.y);
    let g = g_at(x, y);
    let c = cfa_color(id.x, id.y);
    var r = 0.0;
    var b = 0.0;
    if (c == 1u) {
        // Cross neighbors are chroma sites; both differences live on them
        // after combining each side's own and diagonal estimate. Do the
        // same two-step estimate inline: for each cross neighbor, its own
        // chroma is measured; its other chroma comes from its diagonals.
        var dr_h = 0.0; var db_h = 0.0;
        var dr_v = 0.0; var db_v = 0.0;
        for (var k = 0; k < 2; k++) {
            let sx = select(-1, 1, k == 1);
            let hc = cfa_color(u32(mirror_i(x + sx, i32(p.width))), id.y);
            let hd = m_at(x + sx, y) - g_at(x + sx, y);
            let ho = 0.25 * (
                (m_at(x + sx - 1, y - 1) - g_at(x + sx - 1, y - 1)) +
                (m_at(x + sx + 1, y - 1) - g_at(x + sx + 1, y - 1)) +
                (m_at(x + sx - 1, y + 1) - g_at(x + sx - 1, y + 1)) +
                (m_at(x + sx + 1, y + 1) - g_at(x + sx + 1, y + 1)));
            if (hc == 0u) { dr_h += 0.5 * hd; db_h += 0.5 * ho; }
            else { db_h += 0.5 * hd; dr_h += 0.5 * ho; }
            let vc = cfa_color(id.x, u32(mirror_i(y + sx, i32(p.height))));
            let vd = m_at(x, y + sx) - g_at(x, y + sx);
            let vo = 0.25 * (
                (m_at(x - 1, y + sx - 1) - g_at(x - 1, y + sx - 1)) +
                (m_at(x + 1, y + sx - 1) - g_at(x + 1, y + sx - 1)) +
                (m_at(x - 1, y + sx + 1) - g_at(x - 1, y + sx + 1)) +
                (m_at(x + 1, y + sx + 1) - g_at(x + 1, y + sx + 1)));
            if (vc == 0u) { dr_v += 0.5 * vd; db_v += 0.5 * vo; }
            else { db_v += 0.5 * vd; dr_v += 0.5 * vo; }
        }
        let ghh = abs(g_at(x - 1, y) - g_at(x + 1, y));
        let gvv = abs(g_at(x, y - 1) - g_at(x, y + 1));
        let wh = 1.0 / (1e-4 + ghh * ghh);
        let wv = 1.0 / (1e-4 + gvv * gvv);
        r = g + (dr_h * wh + dr_v * wv) / (wh + wv);
        b = g + (db_h * wh + db_v * wv) / (wh + wv);
    } else {
        let own = m_at(x, y) - g;
        let d_nw = m_at(x - 1, y - 1) - g_at(x - 1, y - 1);
        let d_se = m_at(x + 1, y + 1) - g_at(x + 1, y + 1);
        let d_ne = m_at(x + 1, y - 1) - g_at(x + 1, y - 1);
        let d_sw = m_at(x - 1, y + 1) - g_at(x - 1, y + 1);
        let gp = abs(g_at(x - 1, y - 1) - g_at(x + 1, y + 1));
        let gq = abs(g_at(x + 1, y - 1) - g_at(x - 1, y + 1));
        let wp = 1.0 / (1e-4 + gq * gq);
        let wq = 1.0 / (1e-4 + gp * gp);
        let pd = 0.5 * (d_nw + d_se);
        let qd = 0.5 * (d_ne + d_sw);
        let other = g + (pd * wq + qd * wp) / (wp + wq);
        if (c == 0u) {
            r = m_at(x, y);
            b = other;
        } else {
            b = m_at(x, y);
            r = other;
        }
        // Keep green consistent with the measured sample.
        r = select(r, g + own, false);
    }
    rgb[id.y * p.width + id.x] = vec4<f32>(r, g, b, 1.0);
}

fn rgb_at(x: i32, y: i32) -> vec4<f32> {
    let xi = mirror_i(x, i32(p.width));
    let yi = mirror_i(y, i32(p.height));
    return rgb[u32(yi) * p.width + u32(xi)];
}

@compute @workgroup_size(16, 16)
fn suppress_pass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.width || id.y >= p.height) { return; }
    let x = i32(id.x);
    let y = i32(id.y);
    let center = rgb_at(x, y);
    let c = center.g;
    var m3 = 0.0;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            m3 += rgb_at(x + dx, y + dy).g;
        }
    }
    m3 = m3 / 9.0;
    var m7 = 0.0;
    for (var dy = -3; dy <= 3; dy += 2) {
        for (var dx = -3; dx <= 3; dx += 2) {
            m7 += rgb_at(x + dx, y + dy).g;
        }
    }
    m7 = m7 / 16.0;
    let hf = abs(c - m3) + 0.5 * abs(m3 - m7);
    let sigma = sqrt(p.noise_n0 + p.noise_n1 * max(m7, 0.0));
    let level = abs(m7) + 0.01;
    let t0 = max(0.05 * level, 3.0 * sigma);
    let k = clamp((hf - t0) / t0, 0.0, 1.0) * min(p.suppress, 1.0);
    if (k <= 1e-3) { return; }
    // Box mean of the 3×3 chroma, as the CPU stage computes it.
    var cr = 0.0;
    var cb = 0.0;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let q = rgb_at(x + dx, y + dy);
            cr += q.r - q.g;
            cb += q.b - q.g;
        }
    }
    let g = center.g;
    let r2 = g + cr / 9.0;
    let b2v = g + cb / 9.0;
    var outv = center;
    outv.r += k * (r2 - outv.r);
    outv.b += k * (b2v - outv.b);
    rgb[id.y * p.width + id.x] = outv;
}
"#;
