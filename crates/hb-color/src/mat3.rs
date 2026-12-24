//! Small 3×3 matrix helpers, row-major `[[f64; 3]; 3]`.

pub type Mat3 = [[f64; 3]; 3];
pub type Vec3 = [f64; 3];

pub const IDENTITY: Mat3 = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];

pub fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.; 3]; 3];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

pub fn mul_vec(a: &Mat3, v: &Vec3) -> Vec3 {
    [
        a[0][0] * v[0] + a[0][1] * v[1] + a[0][2] * v[2],
        a[1][0] * v[0] + a[1][1] * v[1] + a[1][2] * v[2],
        a[2][0] * v[0] + a[2][1] * v[1] + a[2][2] * v[2],
    ]
}

pub fn scale_rows(a: &Mat3, s: &Vec3) -> Mat3 {
    let mut out = *a;
    for (row, k) in out.iter_mut().zip(s) {
        for v in row.iter_mut() {
            *v *= k;
        }
    }
    out
}

/// `diag(d) · a` is [`scale_rows`]; this is `a · diag(d)`.
pub fn scale_cols(a: &Mat3, d: &Vec3) -> Mat3 {
    let mut out = *a;
    for row in out.iter_mut() {
        for (v, k) in row.iter_mut().zip(d) {
            *v *= k;
        }
    }
    out
}

pub fn det(a: &Mat3) -> f64 {
    a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
}

/// The inverse; `None` when the matrix is singular.
pub fn inv(a: &Mat3) -> Option<Mat3> {
    let d = det(a);
    if d.abs() < 1e-17 {
        return None;
    }
    let r = 1.0 / d;
    Some([
        [
            (a[1][1] * a[2][2] - a[1][2] * a[2][1]) * r,
            (a[0][2] * a[2][1] - a[0][1] * a[2][2]) * r,
            (a[0][1] * a[1][2] - a[0][2] * a[1][1]) * r,
        ],
        [
            (a[1][2] * a[2][0] - a[1][0] * a[2][2]) * r,
            (a[0][0] * a[2][2] - a[0][2] * a[2][0]) * r,
            (a[0][2] * a[1][0] - a[0][0] * a[1][2]) * r,
        ],
        [
            (a[1][0] * a[2][1] - a[1][1] * a[2][0]) * r,
            (a[0][1] * a[2][0] - a[0][0] * a[2][1]) * r,
            (a[0][0] * a[1][1] - a[0][1] * a[1][0]) * r,
        ],
    ])
}

pub fn to_f32(a: &Mat3) -> [[f32; 3]; 3] {
    a.map(|r| r.map(|v| v as f32))
}

pub fn from_f32(a: &[[f32; 3]; 3]) -> Mat3 {
    a.map(|r| r.map(f64::from))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_round_trips() {
        let a = [[0.6, 0.2, 0.1], [0.3, 0.9, -0.1], [0.05, -0.2, 1.2]];
        let i = inv(&a).unwrap();
        let p = mul(&a, &i);
        for (r, row) in p.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                assert!((v - if r == c { 1. } else { 0. }).abs() < 1e-12);
            }
        }
        assert!(inv(&[[1., 2., 3.], [2., 4., 6.], [0., 0., 1.]]).is_none());
    }
}
