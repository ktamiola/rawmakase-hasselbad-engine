//! Malvar–He–Cutler (2004) linear demosaicing: 5×5 gradient-corrected
//! kernels. Cheap, and a stronger baseline than bilinear.

use crate::{Mosaic, RgbImage};
use rayon::prelude::*;

pub fn malvar(m: &Mosaic) -> RgbImage {
    let (w, h) = (m.width, m.height);
    let mut out = RgbImage::new(w, h);
    out.data
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, row)| {
            let yi = y as isize;
            for (x, px) in row.iter_mut().enumerate() {
                let xi = x as isize;
                let at = |dx: isize, dy: isize| m.get_m(xi + dx, yi + dy);
                let c = m.cfa.color(x, y);
                let v = m.get(x, y);
                let cross4 = at(-1, 0) + at(1, 0) + at(0, -1) + at(0, 1);
                let diag4 = at(-1, -1) + at(1, -1) + at(-1, 1) + at(1, 1);
                let axial4 = at(-2, 0) + at(2, 0) + at(0, -2) + at(0, 2);
                match c {
                    1 => {
                        // Green site: chroma left/right is `row_c`, up/down
                        // the other.
                        let row_c = m.cfa.color(x + 1, y);
                        let h2 = at(-2, 0) + at(2, 0);
                        let v2 = at(0, -2) + at(0, 2);
                        // R at green in R row, B column (and mirrored).
                        let along = (5.0 * v + 4.0 * (at(-1, 0) + at(1, 0))
                            - (at(-1, -1) + at(1, -1) + at(-1, 1) + at(1, 1))
                            - h2
                            + 0.5 * v2)
                            / 8.0;
                        let across = (5.0 * v + 4.0 * (at(0, -1) + at(0, 1))
                            - (at(-1, -1) + at(1, -1) + at(-1, 1) + at(1, 1))
                            - v2
                            + 0.5 * h2)
                            / 8.0;
                        let (r, b) = if row_c == 0 {
                            (along, across)
                        } else {
                            (across, along)
                        };
                        *px = [r, v, b];
                    }
                    own => {
                        let g = (4.0 * v + 2.0 * cross4 - axial4) / 8.0;
                        let o = (6.0 * v + 2.0 * diag4 - 1.5 * axial4) / 8.0;
                        *px = if own == 0 { [v, g, o] } else { [o, g, v] };
                    }
                }
            }
        });
    out
}
