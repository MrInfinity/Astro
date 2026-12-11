//! Timing of every op on a full-size 6000×4000×3 frame.
//!
//! `cargo test --release -p astro-post --test timing -- --ignored --nocapture`

use std::time::Instant;

use astro_core::Image;
use astro_core::rng::Rng;
use astro_post::apply_op;
use rayon::prelude::*;
use serde_json::json;

fn big_frame() -> Image {
    let (w, h) = (6000usize, 4000usize);
    let mut rng = Rng::new(1);
    let stars: Vec<(f64, f64, f32)> = (0..20_000)
        .map(|_| (rng.range(0.0, w as f64), rng.range(0.0, h as f64), rng.range(0.01, 0.6) as f32))
        .collect();
    // Bucket stars by row band for fast rendering.
    let band = 16usize;
    let mut bands: Vec<Vec<(f64, f64, f32)>> = vec![Vec::new(); h / band + 1];
    for s in &stars {
        bands[(s.1 as usize) / band].push(*s);
    }
    let mut data = vec![0f32; w * h * 3];
    for (c, plane) in data.chunks_mut(w * h).enumerate() {
        plane.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let mut r = Rng::with_stream(7 + c as u64, y as u64);
            let v = y as f32 / h as f32;
            for (x, p) in row.iter_mut().enumerate() {
                let u = x as f32 / w as f32;
                *p = 0.08 + 0.01 * c as f32 + 0.03 * u + 0.01 * v * v + (0.002 * r.gaussian()) as f32;
            }
            let b = y / band;
            for near in &bands[b.saturating_sub(1)..=(b + 1).min(bands.len() - 1)] {
                for &(sx, sy, a) in near {
                    let dy = y as f64 - sy;
                    if dy.abs() > 8.0 {
                        continue;
                    }
                    let x0 = (sx - 8.0).max(0.0) as usize;
                    let x1 = ((sx + 9.0) as usize).min(w);
                    for (x, p) in row.iter_mut().enumerate().take(x1).skip(x0) {
                        let r2 = (x as f64 - sx).powi(2) + dy * dy;
                        *p += a * (-r2 / 3.2).exp() as f32;
                    }
                }
            }
        });
    }
    Image::from_planar(w, h, 3, data).unwrap()
}

#[test]
#[ignore = "timing on a 24 MP RGB frame; run with --release --ignored --nocapture"]
fn timing_full_frame() {
    let t = Instant::now();
    let img = big_frame();
    eprintln!("synthesize 6000x4000x3: {:.2} s", t.elapsed().as_secs_f64());
    let mask =
        apply_op("mask.luminance@1", &json!({"low": 0.1, "high": 1.0, "fuzziness": 0.05}), &img, None).unwrap().image;
    let cases = [
        ("background.poly@1", json!({})),
        ("background.rbf@1", json!({})),
        ("stretch.mtf@1", json!({"midtones": 0.1})),
        ("stretch.autostf@1", json!({})),
        ("stretch.arcsinh@1", json!({})),
        ("stretch.ghs@1", json!({"D": 6.0, "b": 2.0, "SP": 0.08})),
        ("curves@1", json!({"points": [[0, 0], [0.3, 0.5], [1, 1]]})),
        ("levels@1", json!({"black": 0.05, "gamma": 1.5})),
        ("denoise.starlet@1", json!({})),
        ("deconvolve.rl@1", json!({"fwhm": 2.1, "iterations": 5})),
        ("deconvolve.rl@1", json!({"psf": "moffat", "fwhm": 2.1, "iterations": 5})),
        ("mask.luminance@1", json!({"blur": 2.0})),
        ("mask.stars@1", json!({})),
        ("mask.stars@1", json!({"mode": "starlet"})),
        ("color.neutralize@1", json!({})),
        ("color.white_balance_stars@1", json!({})),
        ("color.saturation@1", json!({})),
        ("color.scnr@1", json!({})),
    ];
    for (op, params) in cases {
        let t = Instant::now();
        let out = apply_op(op, &params, &img, None).unwrap();
        let dt = t.elapsed().as_secs_f64();
        assert_eq!(out.image.width(), 6000);
        eprintln!("{op:<30} {params}: {dt:.2} s");
    }
    let t = Instant::now();
    apply_op("denoise.starlet@1", &json!({}), &img, Some(&mask)).unwrap();
    eprintln!("denoise.starlet@1 with mask: {:.2} s", t.elapsed().as_secs_f64());
}
