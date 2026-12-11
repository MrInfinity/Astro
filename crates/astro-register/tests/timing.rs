//! Timings, ignored by default. Run with
//! `cargo test --release -p astro-register --test timing -- --ignored --nocapture`.

use std::time::Instant;

use astro_core::Image;
use astro_core::geom::Transform;
use astro_core::rng::Rng;
use astro_register::{Interpolation, MatchOptions, register, resample};
use astro_stars::Star;

fn star(x: f64, y: f64, flux: f64) -> Star {
    Star { x, y, flux, peak: 0.0, fwhm: 3.0, hfr: 1.5, eccentricity: 0.0, theta: 0.0, snr: 100.0, saturated: false }
}

/// Two `n`-star lists of a 6000×4000 field related by a 180° rotation plus shift, with jitter.
fn lists(n: usize, seed: u64) -> (Vec<Star>, Vec<Star>) {
    let mut rng = Rng::new(seed);
    let to_ref = Transform::similarity(1.0, std::f64::consts::PI, 6000.0 + 37.0, 4000.0 - 21.0);
    let mut reference = Vec::new();
    let mut frame = Vec::new();
    for _ in 0..n {
        let (x, y) = (rng.range(0.0, 6000.0), rng.range(0.0, 4000.0));
        let flux = 1.0 / (1.0 - 0.999 * rng.uniform());
        let (rx, ry) = to_ref.apply(x, y);
        frame.push(star(x + 0.1 * rng.gaussian(), y + 0.1 * rng.gaussian(), flux));
        reference.push(star(
            rx + 0.1 * rng.gaussian(),
            ry + 0.1 * rng.gaussian(),
            flux * (1.0 + 0.05 * rng.gaussian()),
        ));
    }
    (reference, frame)
}

fn time<T>(label: &str, reps: u32, mut f: impl FnMut() -> T) -> T {
    let mut out = f(); // warm-up
    let start = Instant::now();
    for _ in 0..reps {
        out = f();
    }
    eprintln!("{label}: {:.2} ms", start.elapsed().as_secs_f64() * 1e3 / f64::from(reps));
    out
}

#[test]
#[ignore = "timing"]
fn match_timing() {
    for n in [60, 500, 3000] {
        let (reference, frame) = lists(n, 5);
        let reg = time(&format!("register {n} vs {n} stars"), 20, || {
            register(&reference, &frame, &MatchOptions::default()).unwrap()
        });
        assert!(reg.inliers > n / 2);
    }
}

#[test]
#[ignore = "timing"]
fn resample_timing() {
    let (w, h) = (6000, 4000);
    let mut rng = Rng::new(1);
    let src = Image::from_planar(w, h, 1, (0..w * h).map(|_| rng.uniform() as f32).collect()).unwrap();
    let t = Transform::similarity(1.0, 0.01, 3.3, -2.7);
    for interp in [Interpolation::Lanczos3, Interpolation::Bicubic, Interpolation::Bilinear, Interpolation::Nearest] {
        let out = time(&format!("resample 6000x4000x1 {interp:?}"), 3, || resample(&src, &t, w, h, interp));
        assert_eq!(out.width(), w);
    }
}
