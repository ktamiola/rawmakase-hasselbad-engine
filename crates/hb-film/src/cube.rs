//! Adobe `.cube` 3D LUTs: writing (with the license header the color
//! films must carry), reading and tetrahedral interpolation, as both the
//! DNG SDK and RAWmakase interpolate RGB tables.

use anyhow::{bail, Context, Result};

/// A 3D LUT of `n`³ RGB nodes, red fastest, values 0..1.
#[derive(Clone, Debug)]
pub struct Cube {
    pub n: usize,
    /// `n³` nodes, `[r + n*(g + n*b)]`.
    pub data: Vec<[f32; 3]>,
    pub title: String,
    /// `#` comment lines under the title (credits, licence).
    pub comments: Vec<String>,
}

impl Cube {
    pub fn new(n: usize, title: &str) -> Self {
        Self {
            n,
            data: vec![[0.0; 3]; n * n * n],
            title: title.into(),
            comments: Vec::new(),
        }
    }

    /// Fills the cube from a map of the node's input value (0..1 each).
    pub fn fill(n: usize, title: &str, mut f: impl FnMut([f64; 3]) -> [f64; 3]) -> Self {
        let mut cube = Self::new(n, title);
        let step = 1.0 / (n - 1) as f64;
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    let out = f([r as f64 * step, g as f64 * step, b as f64 * step]);
                    cube.data[r + n * (g + n * b)] = out.map(|v| (v.clamp(0.0, 1.0)) as f32);
                }
            }
        }
        cube
    }

    /// The identity cube: renders exactly as the base profile.
    pub fn identity(n: usize, title: &str) -> Self {
        Self::fill(n, title, |x| x)
    }

    pub fn write(&self) -> String {
        let mut s = format!("TITLE \"{}\"\n", self.title);
        for c in &self.comments {
            s += &format!("# {c}\n");
        }
        s += &format!("LUT_3D_SIZE {}\n", self.n);
        for px in &self.data {
            s += &format!("{:.6} {:.6} {:.6}\n", px[0], px[1], px[2]);
        }
        s
    }

    pub fn read(text: &str) -> Result<Self> {
        let mut n = 0usize;
        let mut title = String::new();
        let mut comments = Vec::new();
        let mut data = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(c) = line.strip_prefix('#') {
                comments.push(c.trim().to_string());
            } else if let Some(t) = line.strip_prefix("TITLE") {
                title = t.trim().trim_matches('"').to_string();
            } else if let Some(s) = line.strip_prefix("LUT_3D_SIZE") {
                n = s.trim().parse().context("LUT_3D_SIZE")?;
            } else if line.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.') {
                let mut v = [0f32; 3];
                let mut parts = line.split_whitespace();
                for c in &mut v {
                    *c = parts
                        .next()
                        .context("three values per node")?
                        .parse()
                        .context("a node value")?;
                }
                data.push(v);
            }
        }
        if n == 0 || data.len() != n * n * n {
            bail!("not a 3D cube: size {n}, {} nodes", data.len());
        }
        Ok(Self {
            n,
            data,
            title,
            comments,
        })
    }

    /// Tetrahedral interpolation at `x` (clamped to 0..1), as the DNG SDK
    /// and RAWmakase sample RGB tables.
    pub fn sample(&self, x: [f64; 3]) -> [f64; 3] {
        let n = self.n;
        let g = x.map(|v| v.clamp(0.0, 1.0) * (n - 1) as f64);
        let i = g.map(|v| (v as usize).min(n - 2));
        let f = [g[0] - i[0] as f64, g[1] - i[1] as f64, g[2] - i[2] as f64];
        let at = |dr: usize, dg: usize, db: usize| -> [f64; 3] {
            self.data[(i[0] + dr) + n * ((i[1] + dg) + n * (i[2] + db))].map(f64::from)
        };
        let (r, gg, b) = (f[0], f[1], f[2]);
        let c000 = at(0, 0, 0);
        let c111 = at(1, 1, 1);
        // The six tetrahedra by the ordering of the fractional parts:
        // out = (1-hi)·c000 + (hi-mid)·p1 + (mid-lo)·p2 + lo·c111, where p1
        // steps along the largest fraction first and p2 adds the second.
        let (p1, p2) = if r >= gg && gg >= b {
            (at(1, 0, 0), at(1, 1, 0))
        } else if r >= b && b >= gg {
            (at(1, 0, 0), at(1, 0, 1))
        } else if b >= r && r >= gg {
            (at(0, 0, 1), at(1, 0, 1))
        } else if gg >= r && r >= b {
            (at(0, 1, 0), at(1, 1, 0))
        } else if gg >= b && b >= r {
            (at(0, 1, 0), at(0, 1, 1))
        } else {
            (at(0, 0, 1), at(0, 1, 1))
        };
        let hi = r.max(gg).max(b);
        let lo = r.min(gg).min(b);
        let mid = r.min(gg).max(r.max(gg).min(b));
        std::array::from_fn(|c| {
            (1.0 - hi) * c000[c] + (hi - mid) * p1[c] + (mid - lo) * p2[c] + lo * c111[c]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_round_trips_and_samples() {
        let c = Cube::identity(9, "id");
        let text = c.write();
        let back = Cube::read(&text).unwrap();
        assert_eq!(back.n, 9);
        for &x in &[
            [0.0, 0.0, 0.0],
            [0.5, 0.25, 0.75],
            [1.0, 1.0, 1.0],
            [0.3, 0.9, 0.1],
        ] {
            let y = back.sample(x);
            for c in 0..3 {
                assert!((y[c] - x[c]).abs() < 1e-6, "{x:?} -> {y:?}");
            }
        }
    }

    #[test]
    fn comments_survive() {
        let mut c = Cube::identity(2, "t");
        c.comments.push("credit line".into());
        let back = Cube::read(&c.write()).unwrap();
        assert_eq!(back.comments, vec!["credit line".to_string()]);
        assert_eq!(back.title, "t");
    }
}
