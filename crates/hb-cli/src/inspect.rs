//! `hb inspect`: decode facts plus the Phase-0 metadata study — true
//! sensor saturation, the gain tags, and the undocumented maker-note
//! tables (0x42, 0x19, 0x36).

use anyhow::Result;
use hb_color::{mat3, space};
use std::path::PathBuf;

pub fn inspect(path: PathBuf) -> Result<()> {
    let bytes = std::fs::read(&path)?;
    println!("== {}", path.display());
    let raw = hb_engine::raw::load(&bytes)?;
    let meta = &raw.meta;
    println!(
        "camera: {} {} | stored {}×{}, visible {}×{} at ({}, {}) | ISO {} | {}s f/{} {}mm | lens {:?}",
        raw.make,
        raw.model,
        raw.width,
        raw.height,
        raw.visible[2],
        raw.visible[3],
        raw.visible[0],
        raw.visible[1],
        meta.iso,
        meta.shutter,
        meta.aperture,
        meta.focal,
        meta.lens,
    );
    println!(
        "levels: black {:?}, white (96% Adobe) {}, file white {:?} | normalized clip per channel {:?}",
        raw.black, raw.white, meta.white_level, raw.clip
    );
    println!(
        "raw clip (plateau analysis): {:?} — file white − clip = {:?}",
        raw.raw_clip,
        meta.white_level
            .map(|wl| raw.raw_clip.map(|c| wl as i64 - c as i64)),
    );
    println!("white balance (as shot, ×): {:?}", raw.wb);
    if let Some(n) = meta.as_shot_neutral {
        println!("as-shot neutral: {n:?}");
    }
    println!(
        "sensor code {:?}, coating {:?} (colour name key), base ISO tag {:?}, total gain tag {:?}",
        meta.sensor_code, meta.coating_code, meta.base_iso, meta.total_gain
    );
    if meta.total_gain.is_some() && meta.iso > 0.0 {
        let implied = meta.iso / meta.base_iso.unwrap_or(100.0);
        println!(
            "  gain check: ISO {} / base {} = {:.2}× vs tag {:?} — {}",
            meta.iso,
            meta.base_iso.unwrap_or(100.0),
            implied,
            meta.total_gain,
            if (implied - meta.total_gain.unwrap_or(0.0)).abs() < 0.05 * implied {
                "tag is the total gain over base ISO (digital above the analog ceiling)"
            } else {
                "tag differs from the ISO ratio"
            }
        );
    }
    if !meta.tag_36.is_empty() {
        println!(
            "maker 0x36 ({} rationals, per-channel triples): {:?}",
            meta.tag_36.len(),
            meta.tag_36
        );
    }

    // The embedded matrix: test both readings against the known Adobe
    // XYZ(D65)→cam matrix for this sensor.
    if let Some(m) = meta.file_matrix {
        println!("file matrix (0xc621/0xc622/0x2a): {m:?}");
        let white = mat3::mul_vec(&m, &[1.0, 1.0, 1.0]);
        println!("  M · (1,1,1) = {white:?}");
        for (name, wp) in [("D50", space::WP_D50), ("D65", space::WP_D65)] {
            let lab = space::xyz_to_lab(&white, &wp);
            println!(
                "    as XYZ against {name}: L* {:.1}, a* {:+.1}, b* {:+.1}",
                lab[0], lab[1], lab[2]
            );
        }
        if let Some(adobe) = raw.cam_xyz {
            // If the file matrix were camera→XYZ, its inverse should match
            // Adobe's XYZ→cam up to per-row scale.
            if let Some(inv) = mat3::inv(&m) {
                let score = |a: &mat3::Mat3, b: &mat3::Mat3| -> f64 {
                    let mut s = 0.0;
                    for i in 0..3 {
                        // Compare normalized rows.
                        let na: f64 = a[i].iter().map(|v| v * v).sum::<f64>().sqrt();
                        let nb: f64 = b[i].iter().map(|v| v * v).sum::<f64>().sqrt();
                        for j in 0..3 {
                            s += (a[i][j] / na - b[i][j] / nb).abs();
                        }
                    }
                    s
                };
                let as_cam_to_xyz = score(&inv, &adobe);
                let as_xyz_to_cam = score(&m, &adobe);
                println!(
                    "  row-shape distance to Adobe XYZ→cam: inverse {as_cam_to_xyz:.3} vs direct {as_xyz_to_cam:.3} → file matrix reads as {}",
                    if as_cam_to_xyz < as_xyz_to_cam {
                        "camera→XYZ-like (inverse matches Adobe)"
                    } else {
                        "XYZ→camera-like"
                    }
                );
            }
        }
    }
    if let Some(ab) = meta.analog_balance {
        println!("analog balance / leading triple (0xc627 or 0x2a): {ab:?}");
    }

    // 0x42: the undocumented per-file table.
    if let Some(t) = &meta.tag_42 {
        let little = true;
        let vals = t.ints(little);
        let n = vals.len();
        let (mn, mx) = (
            vals.iter().min().copied().unwrap_or(0),
            vals.iter().max().copied().unwrap_or(0),
        );
        let mono_down = vals.windows(2).filter(|w| w[1] <= w[0]).count();
        println!(
            "maker 0x42: type {} count {} | min {mn} max {mx} | first 16 {:?} | non-increasing pairs {}/{}",
            t.typ,
            t.count,
            &vals[..n.min(16)],
            mono_down,
            n.saturating_sub(1)
        );
        if n >= 32 {
            let step = n / 16;
            let sampled: Vec<i64> = (0..16).map(|i| vals[i * step]).collect();
            println!("  every {step}th: {sampled:?}");
        }
    }
    if let Some(t) = &meta.tag_19 {
        let head: Vec<u8> = t.data.iter().take(16).copied().collect();
        let tag = String::from_utf8_lossy(&t.data[..4.min(t.data.len())]).to_string();
        println!(
            "maker 0x19: {} bytes, header {:?} ({tag:?}) — per-channel gain block",
            t.data.len(),
            head
        );
    }

    // Which matrix calibrates this body better: the camera's own embedded
    // one or Adobe's fleet value? The one whose assumed-illuminant locus
    // passes closer to the shot's as-shot neutral wins.
    if let Some(n) = meta.as_shot_neutral {
        let residual = |m: &hb_color::mat3::Mat3, name: &str| {
            let p = hb_color::profile::CameraProfile::single(
                name,
                space::ILLUMINANT_D65,
                *m,
            );
            let cct = p.neutral_to_cct(&n);
            let pred = p.neutral_at(cct);
            // Angle between the two neutrals, in degrees.
            let dot: f64 = pred.iter().zip(&n).map(|(a, b)| a * b).sum();
            let na: f64 = pred.iter().map(|v| v * v).sum::<f64>().sqrt();
            let nb: f64 = n.iter().map(|v| v * v).sum::<f64>().sqrt();
            let ang = (dot / (na * nb)).clamp(-1.0, 1.0).acos().to_degrees();
            println!("  {name}: solved CCT {cct:.0} K, neutral residual {ang:.3}°");
        };
        println!("matrix calibration against the as-shot neutral:");
        if let Some(adobe) = raw.cam_xyz {
            residual(&adobe, "Adobe fleet matrix");
        }
        if let Some(file) = meta.file_matrix {
            let mut eff = file;
            if let Some(ab) = meta.analog_balance {
                for (row, g) in eff.iter_mut().zip(ab) {
                    for v in row.iter_mut() {
                        *v *= g;
                    }
                }
            }
            residual(&eff, "camera's embedded matrix (AB folded)");
        }
    }

    // Saturation study: histogram shoulder per channel (2×2 quads so
    // every CFA channel is probed).
    let m = raw.mosaic_view();
    let [l, t, w, h] = raw.visible;
    let mut over = [[0u64; 3]; 4]; // per channel: count ≥ 0.99, ≥ 0.999, == max
    let mut maxv = [0f32; 4];
    let mut probe = |f: &mut dyn FnMut(usize, f32)| {
        for y in (t..t + h - 1).step_by(6) {
            for x in (l..l + w - 1).step_by(6) {
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let c = raw.cfa.channel4(x + dx, y + dy);
                    f(c, m.get(x + dx, y + dy));
                }
            }
        }
    };
    probe(&mut |c, v| {
        if v > maxv[c] {
            maxv[c] = v;
        }
    });
    probe(&mut |c, v| {
        if v >= maxv[c] - 1e-6 {
            over[c][2] += 1;
        }
        if v >= 0.999 * maxv[c] {
            over[c][1] += 1;
        }
        if v >= 0.99 * maxv[c] {
            over[c][0] += 1;
        }
    });
    println!(
        "saturation: normalized max per channel {maxv:?}; pixels at ≥99% / ≥99.9% / == max: {over:?}"
    );
    println!(
        "clipped share of visible pixels: {:.4}%",
        hb_engine::highlights::clipped_share(&raw) * 100.0
    );
    let noise = hb_engine::noise::estimate(&m, raw.visible, raw.clip);
    println!(
        "noise model (normalized): n0 {:?} n1 {:?} → σ at mid-gray {:.5}",
        noise.n0,
        noise.n1,
        noise.sigma(1, 0.18)
    );
    println!(
        "maker note: {} entries: {:?}",
        meta.maker_entries.len(),
        meta.maker_entries
            .iter()
            .map(|e| format!("0x{:04x}(t{} n{})", e.tag, e.typ, e.count))
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!();
    Ok(())
}
