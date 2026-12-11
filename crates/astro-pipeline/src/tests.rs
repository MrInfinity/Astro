//! End-to-end tests on synthetic DSLR sessions.

use super::*;
use astro_core::synth::{
    ExposureSpec, Illumination, SensorModel, SkyModel, StarFieldParams, SynthStar, random_star_field, render,
};
use std::sync::atomic::AtomicBool;

const W: usize = 480;
const H: usize = 320;

fn sensor() -> SensorModel {
    SensorModel { hot_pixel_fraction: 5e-4, ..SensorModel::dslr_like(W, H) }
}

fn sky() -> SkyModel {
    SkyModel { psf_fwhm_px: 3.0, sky_e_per_s: 12.0, gradient: (0.1, 0.05), vignetting: 0.25, ..Default::default() }
}

fn save(path: &Path, img: &Image, kind: FrameKind, exposure: f64) {
    let meta = FrameMeta {
        kind: Some(kind),
        exposure_s: Some(exposure),
        iso: Some(800),
        cfa: sensor().cfa,
        object: Some("Synthetic".into()),
        black_level_adu: Some(sensor().bias_adu),
        ..Default::default()
    };
    let mut h = Header::new();
    meta.write_to(&mut h);
    let opts = WriteOptions { format: SampleFormat::U16, compression: Compression::None };
    astro_io::write(path, img, &h, &opts).unwrap();
}

/// Stars rotated by `angle` about the centre and shifted, as a dithered, slightly rotated sub.
fn moved(stars: &[SynthStar], angle: f64, dx: f64, dy: f64) -> Vec<SynthStar> {
    let (cx, cy) = (W as f64 / 2.0, H as f64 / 2.0);
    let (s, c) = angle.sin_cos();
    stars
        .iter()
        .map(|st| {
            let (x, y) = (st.x - cx, st.y - cy);
            SynthStar { x: cx + c * x - s * y + dx, y: cy + s * x + c * y + dy, ..*st }
        })
        .collect()
}

struct Session {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn session(lights: usize, satellite_in: Option<usize>) -> Session {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    for d in ["lights", "darks", "flats", "bias"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let field = random_star_field(&StarFieldParams { count: 250, ..StarFieldParams::for_sensor(W, H, -20.0, 250, 42) });
    for i in 0..lights {
        let angle = (i as f64 - 2.0) * 0.002;
        let (dx, dy) = ((i % 3) as f64 * 3.3 - 3.0, (i / 3) as f64 * 2.7 - 2.0);
        let mut img =
            render(&sensor(), &sky(), &moved(&field, angle, dx, dy), &ExposureSpec::light(120.0, 100 + i as u64));
        if satellite_in == Some(i) {
            for x in 0..W {
                let y = 60 + x / 5;
                if y < H {
                    img.set(x, y, 0, 0.2);
                }
            }
        }
        save(&root.join(format!("lights/L_{i:03}.fits")), &img, FrameKind::Light, 120.0);
    }
    let other = |illum: Illumination, exp: f64, seed: u64| {
        render(
            &sensor(),
            &sky(),
            &[],
            &ExposureSpec { exposure_s: exp, path: vec![], illumination: illum, seed, noise: true },
        )
    };
    for i in 0..5 {
        save(
            &root.join(format!("darks/D_{i}.fits")),
            &other(Illumination::Dark, 120.0, 500 + i),
            FrameKind::Dark,
            120.0,
        );
        save(&root.join(format!("bias/B_{i}.fits")), &other(Illumination::Dark, 0.0, 600 + i), FrameKind::Bias, 0.0);
        save(
            &root.join(format!("flats/F_{i}.fits")),
            &other(Illumination::Flat { level_e: 4000.0 }, 1.0, 700 + i),
            FrameKind::Flat,
            1.0,
        );
    }
    Session { _dir: dir, root }
}

fn run_plan(plan: &StackPlan) -> StackResult {
    let last = std::sync::Mutex::new(0.0f64);
    let res = run(
        plan,
        &|p| {
            let mut l = last.lock().unwrap();
            assert!(p.fraction >= 0.0 && p.fraction <= 1.0);
            *l = p.fraction;
        },
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!((*last.lock().unwrap() - 1.0).abs() < 1e-9);
    res
}

#[test]
fn stacks_a_calibrated_dithered_session() {
    let s = session(8, Some(2));
    let out = s.root.join("out/stack.xisf");
    let plan = StackPlan::from_folders(&s.root, &out).unwrap();
    assert_eq!((plan.lights.len(), plan.darks.len(), plan.flats.len(), plan.bias.len()), (8, 5, 5, 5));
    let res = run_plan(&plan);

    assert_eq!(res.integrated, 8, "{:#?}", res.frames.iter().map(|f| &f.reason).collect::<Vec<_>>());
    assert_eq!((res.width, res.height, res.channels), (W, H, 3));
    assert_eq!(res.masters.len(), 3);
    assert!((res.total_exposure_s - 960.0).abs() < 1e-6);
    for f in &res.frames {
        let r = f.registration.as_ref().unwrap();
        // Centroids come from 2×2-binned CFA data, so the residual is ~2× a mono frame's.
        assert!(r.rms_px < 0.6, "{:?}", r);
    }
    // Stacking 8 frames cuts background noise by ~√8 relative to one calibrated frame.
    let single = res.frames[res.reference].quality.as_ref().unwrap();
    let stacked = &res.quality;
    assert!(stacked.stars >= single.stars, "{} vs {}", stacked.stars, single.stars);
    assert!((stacked.fwhm - 3.0).abs() < 0.6, "stacked FWHM {}", stacked.fwhm);

    let img = astro_io::read(&out).unwrap();
    assert_eq!(img.meta().stack_count, Some(8));
    // The satellite trail (y = 60 + x/5) is rejected: compare to neighbouring rows.
    let g = img.image.plane(1);
    let on: f32 = (40..200).map(|x| g[(60 + x / 5) * W + x]).sum::<f32>() / 160.0;
    let off: f32 = (40..200).map(|x| g[(60 + x / 5 + 6) * W + x]).sum::<f32>() / 160.0;
    assert!((on - off).abs() < 0.002, "trail residue {on} vs {off}");
    assert!(res.rejected_high.iter().any(|v| *v > 0.0));
    assert!(out.with_extension("json").is_file());
    // Equal-quality frames get similar weights; the reference is not penalized for being the
    // only frame that was not resampled.
    let w: Vec<f64> = res.frames.iter().filter(|f| f.accepted).map(|f| f.weight).collect();
    let (lo, hi) = w.iter().fold((f64::MAX, 0f64), |(a, b), &x| (a.min(x), b.max(x)));
    assert!(hi / lo < 1.15, "weights {w:?}");
    assert!(!plan.cache_dir.exists(), "cache removed");
}

#[test]
fn grading_rejects_cloudy_frame_and_user_exclusions() {
    let s = session(6, None);
    // Replace frame 4 by a "cloudy" one: transparency 20 %.
    let field = random_star_field(&StarFieldParams { count: 250, ..StarFieldParams::for_sensor(W, H, -20.0, 250, 42) });
    let cloudy = render(&sensor(), &SkyModel { transparency: 0.15, ..sky() }, &field, &ExposureSpec::light(120.0, 9));
    save(&s.root.join("lights/L_004.fits"), &cloudy, FrameKind::Light, 120.0);
    let out = s.root.join("stack.fits");
    let mut plan = StackPlan::from_folders(&s.root, &out).unwrap();
    plan.excluded = vec![1];
    plan.darks.clear();
    plan.flats.clear();
    plan.bias.clear();
    let res = run_plan(&plan);
    assert_eq!(res.integrated, 4);
    assert_eq!(res.frames[1].reason.as_deref(), Some("excluded"));
    assert!(res.frames[4].reason.as_deref().is_some_and(|r| r.contains("transparency")), "{:?}", res.frames[4].reason);
}

#[test]
fn bayer_drizzle_doubles_resolution() {
    let s = session(6, None);
    let out = s.root.join("drizzle.xisf");
    let mut plan = StackPlan::from_folders(&s.root, &out).unwrap();
    plan.drizzle = Some(DrizzleOptions { scale: 2.0, pixfrac: 0.8 });
    let res = run_plan(&plan);
    assert_eq!((res.width, res.height), (2 * W, 2 * H));
    let img = astro_io::read(&out).unwrap().image;
    let finite = img.data().iter().filter(|v| v.is_finite()).count() as f64 / img.data().len() as f64;
    assert!(finite > 0.95, "coverage {finite}");
    assert!((res.quality.fwhm - 6.0).abs() < 1.5, "drizzled FWHM {} (2× grid)", res.quality.fwhm);
}

#[test]
fn cancel_stops_early() {
    let s = session(3, None);
    let plan = StackPlan::from_folders(&s.root, &s.root.join("x.xisf")).unwrap();
    let err = run(&plan, &|_| {}, &AtomicBool::new(true)).unwrap_err();
    assert!(matches!(err, PipelineError::Cancelled), "{err}");
}

#[test]
fn folder_names() {
    assert_eq!(folder_kind("Lights"), Some(FrameKind::Light));
    assert_eq!(folder_kind("dark_flats"), Some(FrameKind::DarkFlat));
    assert_eq!(folder_kind("BIAS"), Some(FrameKind::Bias));
    assert_eq!(folder_kind("offsets"), Some(FrameKind::Bias));
    assert_eq!(folder_kind("notes"), None);
}

#[test]
fn eccentricity_rejection_is_relative_to_the_session() {
    let q = |e: f64| {
        Some(astro_stars::FrameQuality {
            stars: 1000,
            fwhm: 4.0,
            hfr: 2.0,
            eccentricity: e,
            background: 0.1,
            noise: 0.01,
            snr: 50.0,
            score: 1.0,
        })
    };
    let g = crate::Grading::default();
    // A wide-angle lens: every frame elongated, none stands out → keep all.
    let wide: Vec<_> = [0.76, 0.77, 0.76, 0.78, 0.77, 0.76].into_iter().map(q).collect();
    assert!(crate::grade(&wide, &g).iter().all(Option::is_none), "{:?}", crate::grade(&wide, &g));
    // Round stars with one trailed frame → reject only that one.
    let bump: Vec<_> = [0.45, 0.48, 0.46, 0.90, 0.47, 0.44].into_iter().map(q).collect();
    let r = crate::grade(&bump, &g);
    assert!(r[3].as_deref().is_some_and(|s| s.starts_with("eccentricity")), "{r:?}");
    assert_eq!(r.iter().filter(|x| x.is_some()).count(), 1, "{r:?}");
}

#[test]
fn overlap_fraction_measures_shared_sky() {
    use astro_core::geom::Transform;
    assert!((crate::overlap_fraction(&Transform::IDENTITY, 600, 400) - 1.0).abs() < 1e-9);
    // Shifted by half the width: about half the reference is still covered.
    let half = Transform::Affine([300.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    let f = crate::overlap_fraction(&half, 600, 400);
    assert!((f - 0.5).abs() < 0.05, "{f}");
}
