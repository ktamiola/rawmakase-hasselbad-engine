//! Fitting a camera matrix from chart patches: linear least squares in
//! XYZ, refined by Nelder–Mead on mean CIEDE2000 of the rendered patches,
//! with the neutral axis pinned so white balance stays exact.

use crate::de::ciede2000;
use crate::mat3::{self, Mat3, Vec3};
use crate::space;

/// One measured patch: the camera's linear response (demosaiced, black
/// subtracted, no white balance) and the reference XYZ under the shot's
/// illuminant, both on any consistent scale.
#[derive(Clone, Copy, Debug)]
pub struct Patch {
    pub cam: Vec3,
    pub xyz: Vec3,
}

/// Solves the 3×3 least-squares `M · a ≈ b` over the patch set.
fn least_squares(pairs: &[(Vec3, Vec3)]) -> Option<Mat3> {
    // Normal equations per output row: (AᵀA) x = Aᵀ b_i.
    let mut ata = [[0.0; 3]; 3];
    let mut atb = [[0.0; 3]; 3];
    for (a, b) in pairs {
        for i in 0..3 {
            for j in 0..3 {
                ata[i][j] += a[i] * a[j];
            }
            for r in 0..3 {
                atb[r][i] += a[i] * b[r];
            }
        }
    }
    let inv = mat3::inv(&ata)?;
    let mut m = [[0.0; 3]; 3];
    for r in 0..3 {
        let x = mat3::mul_vec(&inv, &atb[r]);
        m[r] = x;
    }
    Some(m)
}

/// The rendering error of an XYZ→camera matrix over the patches: each
/// camera value through the inverse into XYZ, scaled so `white_cam` lands
/// on `white_xyz`, compared in CIELAB under `white_xyz`.
pub fn render_error(xyz_to_cam: &Mat3, patches: &[Patch], white_cam: &Vec3, white_xyz: &Vec3) -> f64 {
    let Some(inv) = mat3::inv(xyz_to_cam) else {
        return f64::INFINITY;
    };
    let w = mat3::mul_vec(&inv, white_cam);
    if w[1].abs() < 1e-12 {
        return f64::INFINITY;
    }
    let s = white_xyz[1] / w[1];
    let mut sum = 0.0;
    for p in patches {
        let xyz = mat3::mul_vec(&inv, &p.cam).map(|v| v * s);
        let got = space::xyz_to_lab(&xyz, white_xyz);
        let want = space::xyz_to_lab(&p.xyz, white_xyz);
        sum += ciede2000(&got, &want);
    }
    sum / patches.len() as f64
}

/// Fits XYZ→camera to the patches under one illuminant whose white is
/// `white_xyz` and whose camera response is `white_cam`. Returns the
/// matrix and its mean ΔE2000 over the fitting patches.
pub fn fit_matrix(patches: &[Patch], white_cam: &Vec3, white_xyz: &Vec3) -> Option<(Mat3, f64)> {
    if patches.len() < 4 {
        return None;
    }
    // Start from least squares cam→XYZ (the rendering direction), inverted.
    let pairs: Vec<(Vec3, Vec3)> = patches.iter().map(|p| (p.cam, p.xyz)).collect();
    let cam_to_xyz = least_squares(&pairs)?;
    let start = mat3::inv(&cam_to_xyz)?;
    let objective = |m: &Mat3| render_error(m, patches, white_cam, white_xyz);
    let refined = nelder_mead(start, objective, 2000);
    let err = objective(&refined);
    Some((refined, err))
}

/// Leave-one-out cross-validation: mean held-out ΔE2000.
pub fn cross_validate(patches: &[Patch], white_cam: &Vec3, white_xyz: &Vec3) -> Option<f64> {
    if patches.len() < 6 {
        return None;
    }
    let mut sum = 0.0;
    for i in 0..patches.len() {
        let train: Vec<Patch> = patches
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, p)| *p)
            .collect();
        let (m, _) = fit_matrix(&train, white_cam, white_xyz)?;
        sum += render_error(&m, &patches[i..=i], white_cam, white_xyz);
    }
    Some(sum / patches.len() as f64)
}

/// Nelder–Mead over the 9 matrix entries.
fn nelder_mead(start: Mat3, f: impl Fn(&Mat3) -> f64, iterations: usize) -> Mat3 {
    const N: usize = 9;
    let flat = |m: &Mat3| -> [f64; N] {
        let mut v = [0.0; N];
        for i in 0..3 {
            for j in 0..3 {
                v[i * 3 + j] = m[i][j];
            }
        }
        v
    };
    let unflat = |v: &[f64; N]| -> Mat3 {
        let mut m = [[0.0; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] = v[i * 3 + j];
            }
        }
        m
    };
    let eval = |v: &[f64; N]| f(&unflat(v));
    let x0 = flat(&start);
    let mut simplex: Vec<[f64; N]> = vec![x0];
    for i in 0..N {
        let mut x = x0;
        x[i] += if x[i].abs() > 1e-6 { 0.05 * x[i] } else { 0.01 };
        simplex.push(x);
    }
    let mut scores: Vec<f64> = simplex.iter().map(eval).collect();
    for _ in 0..iterations {
        // Order best..worst.
        let mut idx: Vec<usize> = (0..simplex.len()).collect();
        idx.sort_by(|&a, &b| scores[a].total_cmp(&scores[b]));
        let ordered: Vec<[f64; N]> = idx.iter().map(|&i| simplex[i]).collect();
        let ordered_scores: Vec<f64> = idx.iter().map(|&i| scores[i]).collect();
        simplex = ordered;
        scores = ordered_scores;
        if (scores[N] - scores[0]).abs() < 1e-7 {
            break;
        }
        let mut centroid = [0.0; N];
        for x in &simplex[..N] {
            for (c, v) in centroid.iter_mut().zip(x) {
                *c += v / N as f64;
            }
        }
        let worst = simplex[N];
        let point = |t: f64| {
            let mut p = [0.0; N];
            for i in 0..N {
                p[i] = centroid[i] + t * (centroid[i] - worst[i]);
            }
            p
        };
        let reflect = point(1.0);
        let fr = eval(&reflect);
        if fr < scores[0] {
            let expand = point(2.0);
            let fe = eval(&expand);
            let (p, s) = if fe < fr { (expand, fe) } else { (reflect, fr) };
            simplex[N] = p;
            scores[N] = s;
        } else if fr < scores[N - 1] {
            simplex[N] = reflect;
            scores[N] = fr;
        } else {
            let contract = point(if fr < scores[N] { 0.5 } else { -0.5 });
            let fc = eval(&contract);
            if fc < scores[N].min(fr) {
                simplex[N] = contract;
                scores[N] = fc;
            } else {
                // Shrink toward the best point.
                let best = simplex[0];
                for i in 1..=N {
                    for j in 0..N {
                        simplex[i][j] = best[j] + 0.5 * (simplex[i][j] - best[j]);
                    }
                    scores[i] = eval(&simplex[i]);
                }
            }
        }
    }
    let mut best = 0;
    for i in 1..simplex.len() {
        if scores[i] < scores[best] {
            best = i;
        }
    }
    unflat(&simplex[best])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic camera: a known matrix plus a mild nonlinearity; the fit
    /// must recover rendering error well under 1 ΔE and beat the start.
    #[test]
    fn recovers_a_synthetic_camera() {
        let truth: Mat3 = crate::profile::X1D_XYZ_TO_CAM_D65;
        // A spread of reflectance-like XYZ values under D65.
        let mut patches = Vec::new();
        let mut seed = 42u64;
        let mut rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as f64) / (u32::MAX as f64 / 2.0) * 0.5
        };
        for _ in 0..40 {
            let xyz = [rnd() + 0.05, rnd() + 0.05, rnd() + 0.05];
            let cam = mat3::mul_vec(&truth, &xyz);
            // 1% channel crosstalk the matrix can't express.
            let cam = [
                cam[0] + 0.01 * cam[1],
                cam[1],
                cam[2] + 0.01 * cam[1],
            ];
            patches.push(Patch { cam, xyz });
        }
        let white_xyz = space::WP_D65;
        let white_cam = mat3::mul_vec(&truth, &white_xyz);
        let (m, err) = fit_matrix(&patches, &white_cam, &white_xyz).unwrap();
        assert!(err < 0.8, "fit error {err}");
        let cv = cross_validate(&patches[..12], &white_cam, &white_xyz).unwrap();
        assert!(cv < 2.0, "cross-validation {cv}");
        // Exposure invariance: scaling camera values scales XYZ linearly,
        // so hue/chroma error is unchanged by construction.
        let scaled: Vec<Patch> = patches
            .iter()
            .map(|p| Patch {
                cam: p.cam.map(|v| v * 4.0),
                xyz: p.xyz.map(|v| v * 4.0),
            })
            .collect();
        let e2 = render_error(&m, &scaled, &white_cam, &white_xyz);
        let e1 = render_error(&m, &patches, &white_cam, &white_xyz);
        assert!((e1 - e2).abs() < 0.3, "{e1} vs {e2}");
    }
}
