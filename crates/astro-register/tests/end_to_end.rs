//! Render → detect → register → resample → re-detect on synthetic frames.

use astro_core::Image;
use astro_core::geom::Transform;
use astro_core::synth::{ExposureSpec, SensorModel, SkyModel, StarFieldParams, SynthStar, random_star_field, render};
use astro_register::{Interpolation, MatchOptions, TransformModel, register, resample};
use astro_stars::{DetectOptions, Star, detect};

const W: usize = 640;
const H: usize = 480;

fn sensor() -> SensorModel {
    SensorModel {
        cfa: None,
        channel_qe: [1.0; 3],
        hot_pixel_fraction: 0.0,
        dark_current_e_per_s: 0.0,
        gain_e_per_adu: 1.0,
        saturation_adu: 65535.0,
        ..SensorModel::dslr_like(W, H)
    }
}

fn sky() -> SkyModel {
    // No vignetting or gradient, so a star's flux does not depend on where it lands.
    SkyModel { sky_e_per_s: 20.0, gradient: (0.0, 0.0), vignetting: 0.0, psf_fwhm_px: 3.2, transparency: 1.0 }
}

/// Rotation by `deg` about the frame centre followed by a shift.
fn centred(deg: f64, dx: f64, dy: f64) -> Transform {
    let (cx, cy) = (W as f64 / 2.0, H as f64 / 2.0);
    let rot = Transform::similarity(1.0, deg.to_radians(), 0.0, 0.0);
    Transform::translation(cx + dx, cy + dy).after(&rot).unwrap().after(&Transform::translation(-cx, -cy)).unwrap()
}

/// Replace NaN (outside the resampled footprint) by the median of the finite pixels, so the
/// detector's background mesh sees a plausible sky.
fn fill_nan(img: &Image) -> Image {
    let mut finite: Vec<f32> = img.data().iter().copied().filter(|v| v.is_finite()).collect();
    let mid = finite.len() / 2;
    let median = *finite.select_nth_unstable_by(mid, f32::total_cmp).1;
    let data = img.data().iter().map(|&v| if v.is_finite() { v } else { median }).collect();
    Image::from_planar(img.width(), img.height(), img.channels(), data).unwrap()
}

/// True if every pixel within `r` of `(x, y)` is finite.
fn clear_of_nan(img: &Image, x: f64, y: f64, r: isize) -> bool {
    let (cx, cy) = (x.round() as isize, y.round() as isize);
    (cy - r..=cy + r).all(|yy| {
        (cx - r..=cx + r).all(|xx| {
            xx >= 0
                && yy >= 0
                && (xx as usize) < img.width()
                && (yy as usize) < img.height()
                && img.get(xx as usize, yy as usize, 0).is_finite()
        })
    })
}

fn nearest(stars: &[Star], x: f64, y: f64) -> Option<&Star> {
    stars.iter().min_by(|a, b| (a.x - x).hypot(a.y - y).total_cmp(&(b.x - x).hypot(b.y - y)))
}

#[test]
fn register_and_resample_synthetic_frames() {
    let params =
        StarFieldParams { min_flux: 300.0, max_flux: 40_000.0, ..StarFieldParams::for_sensor(W, H, 120.0, 500, 42) };
    let reference_field = random_star_field(&params);
    // Frame → reference truth; the frame sees each star at truth⁻¹(reference position).
    let truth = centred(7.0, 23.4, -15.7);
    let inv = truth.inverse().unwrap();
    let frame_field: Vec<SynthStar> = reference_field
        .iter()
        .map(|s| {
            let (x, y) = inv.apply(s.x, s.y);
            SynthStar { x, y, ..*s }
        })
        .collect();

    let exp = |seed| ExposureSpec::light(8.0, seed);
    let ref_img = render(&sensor(), &sky(), &reference_field, &exp(1));
    let frame_img = render(&sensor(), &sky(), &frame_field, &exp(2));
    let opts = DetectOptions::default();
    let ref_stars = detect(&ref_img, None, &opts).stars;
    let frame_stars = detect(&frame_img, None, &opts).stars;
    assert!(ref_stars.len() > 60 && frame_stars.len() > 60, "{} / {} stars", ref_stars.len(), frame_stars.len());

    for model in [TransformModel::Affine, TransformModel::Poly2] {
        let reg = register(&ref_stars, &frame_stars, &MatchOptions { model, ..Default::default() }).unwrap();
        assert!(reg.inliers > 40, "{model:?}: {} inliers", reg.inliers);
        assert!(reg.rms_px < 0.3, "{model:?}: rms {}", reg.rms_px);
        eprintln!("{model:?}: {} inliers, rms {:.3} px", reg.inliers, reg.rms_px);
        for (x, y) in [(100.0, 100.0), (540.0, 100.0), (320.0, 240.0), (100.0, 380.0), (540.0, 380.0)] {
            let (e, t) = (reg.to_ref.apply(x, y), truth.apply(x, y));
            let err = (e.0 - t.0).hypot(e.1 - t.1);
            let tol = if model == TransformModel::Affine { 0.05 } else { 0.1 };
            assert!(err < tol, "{model:?}: error {err} px at ({x}, {y})");
        }
    }

    let reg = register(&ref_stars, &frame_stars, &MatchOptions::default()).unwrap();
    let aligned = resample(&frame_img, &reg.from_ref, W, H, Interpolation::Lanczos3);
    let aligned_stars = detect(&fill_nan(&aligned), None, &opts).stars;

    let mut compared = 0;
    let mut ratios = Vec::new();
    let mut worst_offset: f64 = 0.0;
    for s in ref_stars.iter().filter(|s| s.snr > 100.0 && !s.saturated) {
        if !clear_of_nan(&aligned, s.x, s.y, 12) {
            continue;
        }
        let a = nearest(&aligned_stars, s.x, s.y).expect("aligned stars");
        let offset = (a.x - s.x).hypot(a.y - s.y);
        assert!(offset < 0.1, "star at ({:.1}, {:.1}) moved {offset:.3} px (snr {:.0})", s.x, s.y, s.snr);
        worst_offset = worst_offset.max(offset);
        ratios.push(a.flux / s.flux);
        if s.snr > 300.0 {
            assert!((a.flux / s.flux - 1.0).abs() < 0.02, "flux ratio {} (snr {:.0})", a.flux / s.flux, s.snr);
        }
        compared += 1;
    }
    assert!(compared >= 20, "only {compared} stars compared");
    ratios.sort_by(f64::total_cmp);
    let median = ratios[ratios.len() / 2];
    assert!((median - 1.0).abs() < 0.01, "median flux ratio {median}");
    eprintln!("compared {compared} stars: worst centroid offset {worst_offset:.4} px, median flux ratio {median:.4}");
}
