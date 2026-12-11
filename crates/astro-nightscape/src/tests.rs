//! End-to-end tests on the synthetic scene ([`crate::sim`]).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

use astro_core::{CfaPattern, Image};

use crate::sim::{Scene, SceneParams};
use crate::*;

const W: usize = 640;
const H: usize = 420;
const N: usize = 12;

fn params() -> SceneParams {
    let mut p = SceneParams::new(W, H, N);
    p.speedup = 4.0;
    p
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    report: NightscapeReport,
    out: Image,
    foreground: Image,
}

/// Simulate once, add two frames from another aiming, and stack (shared by the tests).
fn fixture() -> &'static Fixture {
    static F: OnceLock<Fixture> = OnceLock::new();
    F.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let p = params();
        sim::write_scene(&root, &p, |_, _| {}).unwrap();
        // Two frames of a different composition (another sky, mirrored, shifted view).
        let scene = Scene::new(&SceneParams { seed: 99, pole: (0.8 * W as f64, -0.5 * H as f64), ..p.clone() });
        let mut header = astro_core::Header::new();
        scene.meta().write_to(&mut header);
        for k in 0..2 {
            let img = scene.render(k, true, false);
            let mut m = Image::new(W, H, 1);
            for y in 0..H {
                for x in 0..W {
                    m.set(x, y, 0, img.get(W - 1 - x, (y + 60).min(H - 1), 0));
                }
            }
            let path = root.join("lights").join(format!("X_{k}.fits"));
            let o = astro_io::WriteOptions {
                format: astro_io::SampleFormat::U16,
                compression: astro_io::Compression::None,
            };
            astro_io::write(&path, &m, &header, &o).unwrap();
        }
        let opts = NightscapeOptions {
            lights: vec![root.join("lights")],
            output: root.join("out.xisf"),
            write_layers: true,
            ..Default::default()
        };
        let mut last = 0.0;
        let report = run(
            &opts,
            |pr| {
                assert!(pr.fraction + 1e-9 >= last, "progress went backwards: {pr:?}");
                last = pr.fraction;
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        let out = astro_io::read(&report.output).unwrap().image;
        let foreground = astro_io::read(report.foreground_output.as_ref().unwrap()).unwrap().image;
        Fixture { _dir: dir, root, report, out, foreground }
    })
}

/// Noise-free, calibrated, debayered frame `k`.
fn truth_frame(k: usize, disturbances: bool) -> Image {
    let scene = Scene::new(&params());
    let mut img = scene.render(k, false, disturbances);
    let b = scene.black_level();
    img.data_mut().iter_mut().for_each(|v| *v -= b);
    astro_calib::debayer(&img, CfaPattern::Rggb, astro_calib::DebayerMethod::Mhc)
}

/// Light `k` as written by the simulator, calibrated and debayered.
fn calibrated_single(k: usize) -> Image {
    let mut img = astro_io::read(fixture().root.join(format!("lights/L_{k:03}.fits"))).unwrap().image;
    let b = Scene::new(&params()).black_level();
    img.data_mut().iter_mut().for_each(|v| *v -= b);
    astro_calib::debayer(&img, CfaPattern::Rggb, astro_calib::DebayerMethod::Mhc)
}

fn green(img: &Image) -> &[f32] {
    img.plane(1.min(img.channels() - 1))
}

fn median(v: &[f32]) -> f32 {
    astro_core::stats::median_in_place(&mut v.to_vec())
}

fn robust_sigma(v: &[f32]) -> f32 {
    let m = median(v);
    let d: Vec<f32> = v.iter().map(|x| (x - m).abs()).collect();
    median(&d) * 1.4826
}

/// Pixels well inside the ground (true) or the sky (false), 30 px from the edge.
fn region(ground: bool) -> Vec<usize> {
    let line = params().horizon();
    (0..W * H)
        .filter(|&i| {
            let (x, y) = (i % W, i / W);
            let d = y as f32 - line[x];
            x > 8 && x < W - 8 && y > 8 && y < H - 8 && if ground { d > 30.0 } else { d < -30.0 }
        })
        .collect()
}

#[test]
fn groups_compositions_and_registers_the_main_one() {
    let f = fixture();
    let r = &f.report;
    assert_eq!(r.frames.len(), N + 2);
    assert_eq!(r.groups[r.group].len(), N, "groups {:?}", r.groups);
    for fr in r.frames.iter().filter(|fr| fr.path.file_name().unwrap().to_string_lossy().starts_with('X')) {
        assert!(!fr.in_sky_stack && !fr.in_foreground_stack);
        assert!(fr.reason.as_deref().unwrap_or("").contains("different composition"), "{:?}", fr.reason);
    }
    assert_eq!(r.sky_frames, N, "{:#?}", r.frames.iter().map(|f| &f.reason).collect::<Vec<_>>());
    assert_eq!(r.foreground_frames, N);
    for fr in r.frames.iter().filter(|f| f.in_sky_stack) {
        let g = fr.registration.as_ref().unwrap();
        assert!(g.rms_px < 0.6, "rms {} for {}", g.rms_px, fr.path.display());
    }
    // The sky did turn: the outer frames are rotated by > 0.3° from the middle one.
    let max_rot =
        r.frames.iter().filter_map(|f| f.registration.as_ref()).map(|g| g.rotation_deg.abs()).fold(0.0, f64::max);
    assert!(max_rot > 0.3, "max rotation {max_rot}");
    assert!(f.root.join("out.json").is_file());
    assert!(r.mask_output.is_file());
}

#[test]
fn horizon_detected_within_a_few_pixels() {
    let r = &fixture().report;
    let truth = params().horizon();
    let got = r.horizon.as_ref().unwrap().to_line(W, H);
    let mut err: Vec<f32> = truth.iter().zip(&got).map(|(a, b)| (a - b).abs()).collect();
    let mean = err.iter().sum::<f32>() / err.len() as f32;
    err.sort_by(f32::total_cmp);
    let p95 = err[err.len() * 95 / 100];
    assert!(mean < 2.0 && p95 < 5.0, "horizon error mean {mean:.2} px, 95th percentile {p95:.2} px");
    // The automatic mask agrees with the truth away from the edge.
    let mask = astro_io::read(&r.mask_output).unwrap().image;
    let wrong_sky = region(false).iter().filter(|&&i| mask.plane(0)[i] < 0.5).count();
    let wrong_ground = region(true).iter().filter(|&&i| mask.plane(0)[i] > 0.5).count();
    assert!(wrong_sky + wrong_ground < W * H / 500, "mislabelled {wrong_sky} sky, {wrong_ground} ground pixels");
}

#[test]
fn sky_stars_are_round_after_registration() {
    let f = fixture();
    let (rq, sq) = (&f.report.reference_quality, &f.report.result_quality);
    assert!(sq.stars > 50, "{sq:?}");
    assert!(sq.fwhm_px < 1.25 * rq.fwhm_px, "stack FWHM {} vs single {}", sq.fwhm_px, rq.fwhm_px);
    assert!(sq.eccentricity < rq.eccentricity + 0.1, "stack ecc {} vs single {}", sq.eccentricity, rq.eccentricity);
    // Negative control: the unregistered (foreground) stack trails the same stars.
    let line = params().horizon();
    let det = astro_stars::detect(&f.foreground, None, &DetectOptions::default());
    let trailed =
        super::sky_quality(&det.stars, &|x, y| x >= 0.0 && (x as usize) < W && f64::from(line[x as usize]) - y > 40.0);
    assert!(
        trailed.eccentricity > sq.eccentricity + 0.15 || trailed.fwhm_px > 1.3 * sq.fwhm_px,
        "unregistered {trailed:?} vs registered {sq:?}"
    );
}

#[test]
fn foreground_is_sharp_and_moving_light_rejected() {
    let f = fixture();
    let truth = truth_frame(N / 2, false);
    let (o, t) = (green(&f.out), green(&truth));
    let px = region(true);
    let res: Vec<f32> = px.iter().map(|&i| o[i] - t[i]).collect();
    let offset = median(&res);
    let sigma = robust_sigma(&res);
    // Compared with one calibrated frame: the stack must be much closer to the truth (lower
    // noise, and no smearing, which would add texture residuals).
    let single = calibrated_single(N / 2);
    let sigma_single = robust_sigma(&px.iter().map(|&i| green(&single)[i] - t[i]).collect::<Vec<_>>());
    assert!(sigma < 0.45 * sigma_single, "foreground residual σ {sigma:e} vs single frame {sigma_single:e}");
    // A smeared foreground would lose fine texture: compare 1-px differences.
    let hp = |img: &[f32]| robust_sigma(&px.iter().map(|&i| img[i] - img[i - 1]).collect::<Vec<_>>());
    let (hp_out, hp_truth) = (hp(o), hp(t));
    assert!(hp_out > 0.8 * hp_truth, "fine detail {hp_out:e} vs truth {hp_truth:e}");
    // The headlamp: within 5σ of the truth at its centre…
    let (lx, ly) = params().light_position();
    let i = ly.round() as usize * W + lx.round() as usize;
    let excess = o[i] - t[i] - offset;
    assert!(excess.abs() < 5.0 * sigma.max(1e-7), "light residual {excess:e}, σ {sigma:e}");
    // …while it was bright in its own frame.
    let lit = truth_frame(params().light_frame.unwrap(), true);
    assert!(green(&lit)[i] - t[i] > 50.0 * sigma);
}

#[test]
fn satellite_rejected_and_snr_improves() {
    let f = fixture();
    let r = &f.report;
    let truth = truth_frame(r.reference, false);
    let (o, t) = (green(&f.out), green(&truth));
    let sky = region(false);
    // Background pixels only (stars leave interpolation residuals).
    let bg = median(&sky.iter().map(|&i| t[i]).collect::<Vec<_>>());
    let quiet: Vec<usize> = sky.iter().copied().filter(|&i| t[i] < bg * 1.02).collect();
    let res: Vec<f32> = quiet.iter().map(|&i| o[i] - t[i]).collect();
    let offset = median(&res);
    let sigma_stack = robust_sigma(&res);
    // The single calibrated reference frame, same comparison.
    let single = calibrated_single(r.reference);
    let sigma_single = robust_sigma(&quiet.iter().map(|&i| green(&single)[i] - t[i]).collect::<Vec<_>>());
    let gain = sigma_single / sigma_stack;
    assert!(gain > 2.2, "noise {sigma_single:e} → {sigma_stack:e} (gain {gain:.2} for {N} frames)");

    // Satellite band (frame `satellite_frame`; within ~10 px after warping).
    let ((ax, ay), (bx, by)) = params().satellite_line();
    let (dx, dy) = (bx - ax, by - ay);
    let len = (dx * dx + dy * dy).sqrt();
    let mut band: Vec<f32> = quiet
        .iter()
        .copied()
        .filter(|&i| (((i % W) as f64 - ax) * dy - ((i / W) as f64 - ay) * dx).abs() / len < 10.0)
        .map(|i| o[i] - t[i] - offset)
        .collect();
    assert!(band.len() > 200);
    band.sort_by(f32::total_cmp);
    let p99 = band[band.len() * 99 / 100];
    assert!(p99 < 4.0 * sigma_stack, "satellite band 99th percentile {p99:e} vs σ {sigma_stack:e}");
    assert!(r.sky_rejected_high.iter().any(|&v| v > 0.0));
}

#[test]
fn horizon_json_and_mask_image_inputs() {
    let f = fixture();
    let dir = tempfile::tempdir().unwrap();
    let opts = NightscapeOptions {
        lights: vec![f.root.join("lights")],
        mask: MaskSource::Horizon { path: f.root.join("horizon_truth.json") },
        feather_px: 0.0,
        output: dir.path().join("a.fits"),
        mask_output: Some(dir.path().join("a_mask.png")),
        foreground: ForegroundCombine::Median,
        ..Default::default()
    };
    let r = run(&opts, |_| {}, &AtomicBool::new(false)).unwrap();
    assert!(dir.path().join("a_mask.png").is_file());
    assert_eq!(r.sky_frames, N);
    // Feed that mask back as an image mask.
    let opts2 = NightscapeOptions {
        mask: MaskSource::Image { path: dir.path().join("a_mask.png") },
        output: dir.path().join("b.xisf"),
        mask_output: None,
        ..opts
    };
    let r2 = run(&opts2, |_| {}, &AtomicBool::new(false)).unwrap();
    assert!((r2.sky_fraction - r.sky_fraction).abs() < 0.01);
    assert!(r2.horizon.is_none());
}

#[test]
fn bad_inputs_are_errors_not_panics() {
    let f = fixture();
    let dir = tempfile::tempdir().unwrap();
    let base = NightscapeOptions { output: dir.path().join("o.xisf"), ..Default::default() };
    let err = |o: &NightscapeOptions| run(o, |_| {}, &AtomicBool::new(false)).unwrap_err();
    assert!(matches!(err(&base), NightscapeError::Input(_)));
    let missing = NightscapeOptions { lights: vec![dir.path().join("nope.nef")], ..base.clone() };
    assert!(matches!(err(&missing), NightscapeError::Input(_)));
    let png =
        NightscapeOptions { lights: vec![f.root.join("lights")], output: dir.path().join("o.png"), ..base.clone() };
    assert!(matches!(err(&png), NightscapeError::Input(_)));
    let bad_mask = NightscapeOptions {
        lights: vec![f.root.join("lights")],
        mask: MaskSource::Points { horizon: HorizonPolyline::new(W, H, vec![]) },
        ..base.clone()
    };
    assert!(matches!(err(&bad_mask), NightscapeError::Input(_)));
    // One frame of each composition: refused rather than stacked into a collage.
    let few = NightscapeOptions {
        lights: vec![
            f.root.join("lights/L_000.fits"),
            f.root.join("lights/X_0.fits"),
            f.root.join("lights/L_006.fits"),
        ],
        ..base.clone()
    };
    match err(&few) {
        NightscapeError::Failed(m) => assert!(m.contains("composition"), "{m}"),
        e => panic!("unexpected {e}"),
    }
    let cancelled = NightscapeOptions { lights: vec![f.root.join("lights")], ..base };
    assert!(matches!(run(&cancelled, |_| {}, &AtomicBool::new(true)), Err(NightscapeError::Cancelled)));
    assert!(!dir.path().join("o.nightscape-cache").exists(), "cache removed");
}

#[test]
fn mask_preview_shows_the_horizon() {
    let f = fixture();
    let p = mask_preview(&[f.root.join("lights")], &MaskSource::Auto, 400, true, &AtomicBool::new(false)).unwrap();
    assert_eq!(&p.jpeg[..2], &[0xFF, 0xD8]);
    assert!(p.width <= 400 && p.frame_width == W && p.frame_height == H);
    assert!(p.groups.len() >= 2, "the mirrored frames form their own group: {:?}", p.groups);
    let got = p.horizon.unwrap().to_line(W, H);
    let truth = params().horizon();
    let mean = got.iter().zip(&truth).map(|(a, b)| (a - b).abs()).sum::<f32>() / W as f32;
    assert!(mean < 6.0, "preview horizon error {mean}");
}
