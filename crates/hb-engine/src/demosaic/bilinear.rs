//! Bilinear demosaicing: the reference floor every other method must beat.

use crate::{Mosaic, RgbImage};
use rayon::prelude::*;

pub fn bilinear(m: &Mosaic) -> RgbImage {
    let (w, h) = (m.width, m.height);
    let mut out = RgbImage::new(w, h);
    out.data
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, row)| {
            let yi = y as isize;
            for (x, px) in row.iter_mut().enumerate() {
                let xi = x as isize;
                let cross = |dx: isize, dy: isize| m.get_m(xi + dx, yi + dy);
                let c = m.cfa.color(x, y);
                let v = m.get(x, y);
                match c {
                    1 => {
                        // Green site: the row tells which chroma sits beside.
                        let left = m.cfa.color(x.wrapping_sub(1).min(x), y);
                        let horiz = 0.5 * (cross(-1, 0) + cross(1, 0));
                        let vert = 0.5 * (cross(0, -1) + cross(0, 1));
                        let (r, b) = if left == 0 || m.cfa.color(x + 1, y) == 0 {
                            (horiz, vert)
                        } else {
                            (vert, horiz)
                        };
                        *px = [r, v, b];
                    }
                    own => {
                        let g = 0.25 * (cross(-1, 0) + cross(1, 0) + cross(0, -1) + cross(0, 1));
                        let o = 0.25
                            * (cross(-1, -1) + cross(1, -1) + cross(-1, 1) + cross(1, 1));
                        *px = if own == 0 { [v, g, o] } else { [o, g, v] };
                    }
                }
            }
        });
    out
}
