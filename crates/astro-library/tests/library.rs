//! End-to-end tests of the folder library on synthetic FITS frames.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use astro_core::synth::{ExposureSpec, SensorModel, SkyModel, StarFieldParams, random_star_field, render};
use astro_core::{CfaPattern, FrameKind, FrameMeta, Header};
use astro_io::{SampleFormat, WriteOptions};
use astro_library::{
    Frame, FrameQuery, FrameStatus, ImportMode, IngestOptions, IngestProgress, Library, NewMaster, NewStack,
    sidecar_path,
};
use astro_stars::FrameQuality;

const W: usize = 160;
const H: usize = 120;

/// Write a synthetic CFA frame as 16-bit FITS with the header from `meta`.
fn write_frame(path: &Path, meta: &FrameMeta, seed: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let sensor = SensorModel { hot_pixel_fraction: 0.0, ..SensorModel::dslr_like(W, H) };
    let stars =
        random_star_field(&StarFieldParams { min_flux: 300.0, ..StarFieldParams::for_sensor(W, H, 0.0, 25, 7) });
    let sky = SkyModel { psf_fwhm_px: 3.0, ..Default::default() };
    let img = render(&sensor, &sky, &stars, &ExposureSpec::light(meta.exposure_s.unwrap_or(30.0), seed));
    let mut h = Header::new();
    meta.write_to(&mut h);
    astro_io::write(path, &img, &h, &WriteOptions { format: SampleFormat::U16, ..Default::default() }).unwrap();
}

fn meta(kind: Option<FrameKind>, object: Option<&str>, filter: Option<&str>) -> FrameMeta {
    FrameMeta {
        kind,
        object: object.map(str::to_owned),
        filter: filter.map(str::to_owned),
        date_obs: Some("2026-12-09T03:00:00".into()),
        exposure_s: Some(120.0),
        iso: Some(800),
        sensor_temp_c: Some(4.5),
        cfa: Some(CfaPattern::Rggb),
        instrument: Some("ZWO ASI2600MC".into()),
        ra_deg: object.map(|_| 83.82),
        dec_deg: object.map(|_| -5.39),
        ..Default::default()
    }
}

/// A source folder with one file of every kind, classified by different rules.
/// Returns the source root and the number of image files in it.
fn make_source(dir: &Path) -> usize {
    // Header IMAGETYP + OBJECT.
    write_frame(&dir.join("night1/L_0001.fits"), &meta(Some(FrameKind::Light), Some("M42"), None), 1);
    write_frame(&dir.join("night1/L_0002.fits"), &meta(Some(FrameKind::Light), Some("M42"), None), 2);
    // Header IMAGETYP wins over a misleading folder name.
    write_frame(&dir.join("lights/frame_0003.fits"), &meta(Some(FrameKind::Dark), None, None), 3);
    // Folder names.
    write_frame(&dir.join("Flats/f_0001.fit"), &meta(None, None, None), 4);
    write_frame(&dir.join("calib/Bias/b_0001.fits"), &meta(None, None, None), 5);
    write_frame(&dir.join("calib/Dark Flats/df_0001.fits"), &meta(None, None, None), 6);
    // No hint at all: a light, target and filter from the header.
    write_frame(&dir.join("misc/x_0001.fits"), &meta(None, Some("NGC 7000"), Some("Ha")), 7);
    // Ignored: not an image, and inside a hidden folder.
    std::fs::write(dir.join("notes.txt"), b"clear skies").unwrap();
    write_frame(&dir.join(".thumbs/hidden.fits"), &meta(None, None, None), 8);
    7
}

fn no_progress(_: IngestProgress) {}

fn ingest(lib: &Library, src: &Path, opts: &IngestOptions) -> astro_library::IngestReport {
    lib.ingest(src, opts, &no_progress, &AtomicBool::new(false)).unwrap()
}

fn rel(lib: &Library, f: &Frame) -> String {
    f.path.strip_prefix(lib.root()).unwrap().to_string_lossy().replace('\\', "/")
}

/// Everything that must survive a reindex, without database ids.
fn snapshot(lib: &Library) -> String {
    let targets: Vec<_> = lib
        .targets()
        .unwrap()
        .into_iter()
        .map(|t| (t.slug, t.name, t.ra_deg, t.dec_deg, t.frame_count, t.total_exposure_s))
        .collect();
    let sessions: Vec<_> = lib
        .sessions(None)
        .unwrap()
        .into_iter()
        .map(|s| (s.date, s.site, s.path, s.light_count, s.total_exposure_s))
        .collect();
    let mut frames: Vec<_> = lib
        .frames(&FrameQuery::default())
        .unwrap()
        .into_iter()
        .map(|f| {
            let session = f.session_id.map(|id| sessions_by_id(lib, id));
            (Frame { id: 0, session_id: None, target_id: None, ..f }, session)
        })
        .collect();
    frames.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    let masters: Vec<_> =
        lib.masters(None).unwrap().into_iter().map(|m| astro_library::Master { id: 0, ..m }).collect();
    let stacks: Vec<_> =
        lib.stacks(None).unwrap().into_iter().map(|s| astro_library::Stack { id: 0, target_id: None, ..s }).collect();
    format!("{targets:?}\n{sessions:?}\n{frames:?}\n{masters:?}\n{stacks:?}")
}

fn sessions_by_id(lib: &Library, id: i64) -> PathBuf {
    lib.sessions(None).unwrap().into_iter().find(|s| s.id == id).unwrap().path
}

#[test]
fn ingest_classifies_and_places_files() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("card");
    let n = make_source(&src);
    let lib = Library::open(&tmp.path().join("lib")).unwrap();
    let progress = Mutex::new(Vec::new());
    let opts = IngestOptions { site: Some("Back Yard".into()), analyze: true, ..Default::default() };
    let report = lib.ingest(&src, &opts, &|p| progress.lock().unwrap().push(p), &AtomicBool::new(false)).unwrap();
    assert_eq!(report.added, n, "{report:?}");
    assert!(report.failed.is_empty() && !report.cancelled);
    assert_eq!(report.skipped_duplicates, 0);
    assert_eq!(report.frames.len(), n);
    assert_eq!(report.sessions.len(), 2);
    let progress = progress.into_inner().unwrap();
    assert_eq!(progress.len(), n + 1);
    assert_eq!(progress.iter().map(|p| p.done).max(), Some(n));
    assert!(progress.iter().all(|p| p.total == n));

    let session = "targets/m42/sessions/2026-12-08_back-yard";
    let expect = [
        (format!("{session}/lights/nofilter/L_0001.fits"), FrameKind::Light),
        (format!("{session}/lights/nofilter/L_0002.fits"), FrameKind::Light),
        ("calibration/zwo-asi2600mc/darks/2026-12-08/frame_0003.fits".into(), FrameKind::Dark),
        ("calibration/zwo-asi2600mc/flats/2026-12-08/f_0001.fit".into(), FrameKind::Flat),
        ("calibration/zwo-asi2600mc/bias/2026-12-08/b_0001.fits".into(), FrameKind::Bias),
        ("calibration/zwo-asi2600mc/darkflats/2026-12-08/df_0001.fits".into(), FrameKind::DarkFlat),
        ("targets/ngc-7000/sessions/2026-12-08_back-yard/lights/ha/x_0001.fits".into(), FrameKind::Light),
    ];
    let frames = lib.frames(&FrameQuery::default()).unwrap();
    assert_eq!(frames.len(), n);
    for (path, kind) in &expect {
        let f = frames.iter().find(|f| &rel(&lib, f) == path).unwrap_or_else(|| panic!("{path} missing"));
        assert_eq!(f.kind, *kind, "{path}");
        assert!(f.path.is_file() && sidecar_path(&f.path).is_file(), "{path}");
        assert_eq!(f.camera, "zwo-asi2600mc");
        assert_eq!(f.night, "2026-12-08");
        assert_eq!((f.width, f.height), (W as u32, H as u32));
        assert_eq!(f.cfa, Some(CfaPattern::Rggb));
        assert_eq!(f.iso, Some(800));
        assert_eq!(f.utc.as_deref(), Some("2026-12-09T03:00:00"));
        assert_eq!(f.status, FrameStatus::Pending);
        // Only lights are analyzed.
        assert_eq!(f.quality.is_some(), *kind == FrameKind::Light, "{path}");
        assert_eq!(f.session_id.is_some(), *kind == FrameKind::Light);
        assert_eq!(lib.frame(f.id).unwrap().as_ref(), Some(f));
    }
    let q = frames.iter().find_map(|f| f.quality.clone()).unwrap();
    assert!(q.stars > 0 && q.fwhm > 1.0, "{q:?}");

    // Sidecar content.
    let light = frames.iter().find(|f| rel(&lib, f).ends_with("L_0001.fits")).unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(sidecar_path(&light.path)).unwrap()).unwrap();
    assert_eq!(doc["schema"], "astro-app/frame@1");
    assert_eq!(doc["hash"], light.hash.as_str());
    assert_eq!(doc["kind"], "light");
    assert_eq!(doc["status"], "pending");
    assert_eq!(doc["meta"]["object"], "M42");
    assert!(doc["original_path"].as_str().unwrap().ends_with("L_0001.fits"));
    assert!(doc["quality"]["stars"].as_u64().unwrap() > 0);

    // Targets and sessions.
    let targets = lib.targets().unwrap();
    assert_eq!(targets.iter().map(|t| t.slug.as_str()).collect::<Vec<_>>(), ["m42", "ngc-7000"]);
    let m42 = &targets[0];
    assert_eq!((m42.name.as_str(), m42.frame_count, m42.total_exposure_s), ("M42", 2, 240.0));
    assert_eq!((m42.ra_deg, m42.dec_deg), (Some(83.82), Some(-5.39)));
    let sessions = lib.sessions(Some(m42.id)).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].date, "2026-12-08");
    assert_eq!(sessions[0].site.as_deref(), Some("Back Yard"));
    assert_eq!(sessions[0].light_count, 2);
    assert!(sessions[0].path.join("session.json").is_file());
    assert!(lib.root().join("targets/m42/target.json").is_file());

    // Queries.
    let q = |q: FrameQuery| lib.frames(&q).unwrap().len();
    assert_eq!(q(FrameQuery { kind: Some(FrameKind::Light), ..Default::default() }), 3);
    assert_eq!(q(FrameQuery { target_id: Some(m42.id), ..Default::default() }), 2);
    assert_eq!(q(FrameQuery { session_id: Some(sessions[0].id), ..Default::default() }), 2);
    assert_eq!(q(FrameQuery { camera: Some("zwo-asi2600mc".into()), ..Default::default() }), n);
    assert_eq!(q(FrameQuery { camera: Some("other".into()), ..Default::default() }), 0);
    assert_eq!(q(FrameQuery { status: Some(FrameStatus::Pending), limit: Some(3), ..Default::default() }), 3);
    assert_eq!(q(FrameQuery { limit: Some(100), offset: Some(5), ..Default::default() }), n - 5);

    // The hidden folder and the text file were ignored; originals are untouched.
    assert!(src.join("night1/L_0001.fits").is_file() && src.join(".thumbs/hidden.fits").is_file());
}

#[test]
fn duplicates_are_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("card");
    let n = make_source(&src);
    let lib = Library::open(&tmp.path().join("lib")).unwrap();
    let first = ingest(&lib, &src, &IngestOptions::default());
    assert_eq!(first.added, n);

    let again = ingest(&lib, &src, &IngestOptions::default());
    assert_eq!((again.added, again.skipped_duplicates), (0, n));
    assert!(again.frames.is_empty() && again.sessions.is_empty());

    // The same content under another name, and twice within one source.
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::copy(src.join("night1/L_0001.fits"), other.join("copy.fits")).unwrap();
    write_frame(&other.join("new_a.fits"), &meta(Some(FrameKind::Light), Some("M42"), None), 100);
    std::fs::copy(other.join("new_a.fits"), other.join("new_b.fits")).unwrap();
    let r = ingest(&lib, &other, &IngestOptions::default());
    assert_eq!((r.added, r.skipped_duplicates), (1, 2), "{r:?}");
    assert_eq!(lib.frames(&FrameQuery::default()).unwrap().len(), n + 1);
}

#[test]
fn name_collisions_get_hash_suffix() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = Library::open(&tmp.path().join("lib")).unwrap();
    let src = tmp.path().join("src");
    // Same file name, different content, same destination folder.
    write_frame(&src.join("a/L_0001.fits"), &meta(Some(FrameKind::Light), Some("M42"), None), 1);
    write_frame(&src.join("b/L_0001.fits"), &meta(Some(FrameKind::Light), Some("M42"), None), 2);
    let r = ingest(&lib, &src, &IngestOptions::default());
    assert_eq!(r.added, 2);
    let mut names: Vec<String> = lib
        .frames(&FrameQuery::default())
        .unwrap()
        .iter()
        .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names[0], "L_0001.fits");
    assert!(
        names[1].starts_with("L_0001_") && names[1].ends_with(".fits") && names[1].len() == "L_0001_.fits".len() + 8
    );
}

#[test]
fn reindex_reproduces_index_and_keeps_status() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("card");
    make_source(&src);
    let root = tmp.path().join("lib");
    let lib = Library::open(&root).unwrap();
    ingest(&lib, &src, &IngestOptions { target: Some("Orion Nebula".into()), ..Default::default() });

    let lights = lib.frames(&FrameQuery { kind: Some(FrameKind::Light), ..Default::default() }).unwrap();
    // A target override applies to every light.
    assert!(lights.iter().all(|f| rel(&lib, f).starts_with("targets/orion-nebula/sessions/2026-12-08_site/")));
    lib.set_status(lights[0].id, FrameStatus::Rejected, Some("clouds")).unwrap();
    lib.set_status(lights[1].id, FrameStatus::Accepted, Some("ignored for accepted frames")).unwrap();
    let quality = FrameQuality {
        stars: 42,
        fwhm: 2.5,
        hfr: 1.3,
        eccentricity: 0.3,
        background: 0.01,
        noise: 0.001,
        snr: 30.0,
        score: 6.7,
    };
    lib.set_quality(lights[1].id, &quality).unwrap();

    let f0 = lib.frame(lights[0].id).unwrap().unwrap();
    assert_eq!((f0.status, f0.reject_reason.as_deref()), (FrameStatus::Rejected, Some("clouds")));
    let f1 = lib.frame(lights[1].id).unwrap().unwrap();
    assert_eq!(
        (f1.status, f1.reject_reason.as_deref(), f1.quality.as_ref()),
        (FrameStatus::Accepted, None, Some(&quality))
    );
    // Rejected lights do not count towards totals.
    let t = &lib.targets().unwrap()[0];
    assert_eq!((t.name.as_str(), t.frame_count, t.total_exposure_s), ("Orion Nebula", 2, 240.0));

    // A master and a stack must survive too.
    let master_path = lib.master_dir("zwo-asi2600mc").join("dark_120s.fits");
    write_frame(&master_path, &meta(Some(FrameKind::Dark), None, None), 50);
    lib.add_master(&NewMaster {
        camera: "zwo-asi2600mc".into(),
        kind: FrameKind::Dark,
        iso: Some(800),
        exposure_s: Some(120.0),
        temp_c: Some(4.0),
        n_frames: 20,
        path: master_path,
        recipe_hash: Some("abc".into()),
    })
    .unwrap();
    let stack_path = lib.stack_dir("orion-nebula").join("stack.fits");
    write_frame(&stack_path, &meta(Some(FrameKind::Light), Some("Orion Nebula"), None), 51);
    let stack = lib
        .add_stack(&NewStack {
            target_slug: "orion-nebula".into(),
            path: stack_path,
            recipe_hash: Some("def".into()),
            total_exposure_s: 240.0,
            n_frames: 2,
            stats_json: serde_json::json!({ "rejected_px": 0.01 }),
        })
        .unwrap();
    assert_eq!(stack.target_id, Some(t.id));
    assert_eq!(lib.stacks(Some(t.id)).unwrap().len(), 1);

    let before = snapshot(&lib);
    assert_eq!(lib.reindex().unwrap(), 7);
    assert_eq!(snapshot(&lib), before);
    let rejected = lib.frames(&FrameQuery { status: Some(FrameStatus::Rejected), ..Default::default() }).unwrap();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].reject_reason.as_deref(), Some("clouds"));

    // Losing the index entirely: reopening rebuilds it from disk, and the library id is kept.
    let id = lib.id().to_owned();
    drop(lib);
    for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(root.join(name));
    }
    let lib = Library::open(&root).unwrap();
    assert_eq!(lib.id(), id);
    assert_eq!(snapshot(&lib), before);
}

#[test]
fn find_master_matching_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = Library::open(tmp.path()).unwrap();
    let cam = "nikon-d5600";
    let add = |name: &str, kind: FrameKind, iso: Option<u32>, exp: Option<f64>, temp: Option<f64>| {
        let path = lib.master_dir(cam).join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, name).unwrap();
        let m = NewMaster {
            camera: cam.into(),
            kind,
            iso,
            exposure_s: exp,
            temp_c: temp,
            n_frames: 10,
            path,
            recipe_hash: None,
        };
        let added = lib.add_master(&m).unwrap();
        // Keep creation times distinct so "newest" is well defined.
        std::thread::sleep(std::time::Duration::from_millis(5));
        added
    };
    let dark_old = add("dark_old.fits", FrameKind::Dark, Some(800), Some(120.0), Some(10.0));
    let dark_new = add("dark_new.fits", FrameKind::Dark, Some(800), Some(120.0), Some(10.2));
    let dark_cold = add("dark_cold.fits", FrameKind::Dark, Some(800), Some(120.0), Some(2.0));
    let dark_60 = add("dark_60.fits", FrameKind::Dark, Some(800), Some(60.0), Some(10.0));
    let dark_1600 = add("dark_1600.fits", FrameKind::Dark, Some(1600), Some(120.0), Some(10.0));
    let dark_notemp = add("dark_notemp.fits", FrameKind::Dark, Some(800), Some(300.0), None);
    let bias = add("bias.fits", FrameKind::Bias, Some(800), Some(0.0005), None);
    let flat = add("flat.fits", FrameKind::Flat, Some(100), Some(0.5), None);
    assert_eq!(lib.masters(Some(cam)).unwrap().len(), 8);
    assert_eq!(lib.masters(Some("other")).unwrap().len(), 0);
    assert!(dark_old.path.starts_with(lib.root()) && sidecar_path(&dark_old.path).is_file());

    let find = |kind, iso, exp, temp| lib.find_master(cam, kind, iso, exp, temp).unwrap().map(|m| m.id);
    // Same nearest whole degree: the newest wins.
    assert_eq!(find(FrameKind::Dark, Some(800), Some(120.0), Some(10.1)), Some(dark_new.id));
    // Nearest temperature.
    assert_eq!(find(FrameKind::Dark, Some(800), Some(120.0), Some(3.0)), Some(dark_cold.id));
    // Exposure within 1 %.
    assert_eq!(find(FrameKind::Dark, Some(800), Some(119.0), Some(10.0)), Some(dark_new.id));
    assert_eq!(find(FrameKind::Dark, Some(800), Some(60.3), Some(10.0)), Some(dark_60.id));
    assert_eq!(find(FrameKind::Dark, Some(800), Some(90.0), Some(10.0)), None);
    // ISO must match when given.
    assert_eq!(find(FrameKind::Dark, Some(1600), Some(120.0), Some(10.0)), Some(dark_1600.id));
    assert_eq!(find(FrameKind::Dark, Some(3200), Some(120.0), None), None);
    // Temperature beyond 5 °C does not match; unknown temperatures do.
    assert_eq!(find(FrameKind::Dark, Some(800), Some(120.0), Some(20.0)), None);
    assert_eq!(find(FrameKind::Dark, Some(800), Some(300.0), Some(20.0)), Some(dark_notemp.id));
    // Unknown frame temperature: no temperature preference, newest wins.
    assert_eq!(find(FrameKind::Dark, Some(800), Some(120.0), None), Some(dark_cold.id));
    // Exposure is irrelevant for bias and flats; kind and camera must match.
    assert_eq!(find(FrameKind::Bias, Some(800), Some(120.0), Some(10.0)), Some(bias.id));
    assert_eq!(find(FrameKind::Flat, None, Some(2.0), None), Some(flat.id));
    assert_eq!(find(FrameKind::DarkFlat, None, None, None), None);
    assert_eq!(lib.find_master("canon-6d", FrameKind::Bias, None, None, None).unwrap(), None);

    // Re-registering a path replaces it; files outside the library are refused.
    let again = add("bias.fits", FrameKind::Bias, Some(800), None, Some(3.0));
    assert_eq!(lib.masters(Some(cam)).unwrap().len(), 8);
    assert_eq!(lib.find_master(cam, FrameKind::Bias, None, None, None).unwrap().unwrap().temp_c, again.temp_c);
    let outside = tempfile::tempdir().unwrap();
    let p = outside.path().join("m.fits");
    std::fs::write(&p, b"x").unwrap();
    let m = NewMaster {
        camera: cam.into(),
        kind: FrameKind::Bias,
        iso: None,
        exposure_s: None,
        temp_c: None,
        n_frames: 1,
        path: p,
        recipe_hash: None,
    };
    assert!(lib.add_master(&m).is_err());
}

#[test]
fn preview_is_generated_and_cached() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    write_frame(&src.join("L_0001.fits"), &meta(Some(FrameKind::Light), Some("M42"), None), 1);
    let lib = Library::open(&tmp.path().join("lib")).unwrap();
    let id = ingest(&lib, &src, &IngestOptions::default()).frames[0];
    let frame = lib.frame(id).unwrap().unwrap();
    let p = lib.preview_jpeg(id, 64).unwrap();
    assert_eq!(p, lib.cache_dir().join("previews").join(format!("{}_64.jpg", frame.hash)));
    let jpg = std::fs::read(&p).unwrap();
    assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
    assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9]);
    let modified = std::fs::metadata(&p).unwrap().modified().unwrap();
    assert_eq!(lib.preview_jpeg(id, 64).unwrap(), p);
    assert_eq!(std::fs::metadata(&p).unwrap().modified().unwrap(), modified);
    assert_ne!(lib.preview_jpeg(id, 32).unwrap(), p);
    assert!(lib.preview_jpeg(id, 0).is_err());
    assert!(lib.preview_jpeg(id + 1000, 64).is_err());
    // The cache is not mistaken for library content.
    assert_eq!(lib.reindex().unwrap(), 1);
}

fn image_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(image_files(&p));
        } else if p.extension().is_some_and(|e| e == "fits" || e == "fit") {
            out.push(p);
        }
    }
    out
}

#[test]
fn import_modes() {
    let tmp = tempfile::tempdir().unwrap();
    for mode in [ImportMode::Copy, ImportMode::HardLinkOrCopy, ImportMode::Move] {
        let base = tmp.path().join(format!("{mode:?}"));
        let src = base.join("src");
        let n = make_source(&src);
        let originals: Vec<(PathBuf, Vec<u8>)> =
            image_files(&src).into_iter().map(|p| (p.clone(), std::fs::read(&p).unwrap())).collect();
        let lib = Library::open(&base.join("lib")).unwrap();
        let r = ingest(&lib, &src, &IngestOptions { mode, ..Default::default() });
        assert_eq!(r.added, n, "{mode:?}");
        for f in lib.frames(&FrameQuery::default()).unwrap() {
            let bytes = std::fs::read(&f.path).unwrap();
            assert_eq!(blake3::hash(&bytes).to_hex().as_str(), f.hash, "{mode:?}");
        }
        let left: Vec<PathBuf> = image_files(&src);
        if mode == ImportMode::Move {
            // Only the hidden (never scanned) file remains.
            assert_eq!(left.len(), 1, "{left:?}");
            assert!(left[0].to_string_lossy().contains(".thumbs"));
        } else {
            for (p, bytes) in &originals {
                assert_eq!(&std::fs::read(p).unwrap(), bytes, "{mode:?}: original changed");
            }
        }
        if mode == ImportMode::Copy {
            // A real copy: changing the library file leaves the original alone.
            let f = &lib.frames(&FrameQuery::default()).unwrap()[0];
            std::fs::write(&f.path, b"changed").unwrap();
            assert!(originals.iter().all(|(p, b)| &std::fs::read(p).unwrap() == b));
        }
    }
}

#[test]
fn cancel_stops_and_keeps_finished_work() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let n = 24;
    for i in 0..n {
        write_frame(&src.join(format!("lights/L_{i:04}.fits")), &meta(None, Some("M31"), None), i as u64);
    }
    let lib = Library::open(&tmp.path().join("lib")).unwrap();

    // Cancelled before starting: nothing happens.
    let cancel = AtomicBool::new(true);
    let r = lib.ingest(&src, &IngestOptions::default(), &no_progress, &cancel).unwrap();
    assert!(r.cancelled);
    assert_eq!(r.added, 0);
    assert!(lib.frames(&FrameQuery::default()).unwrap().is_empty());
    assert!(image_files(&lib.root().join("targets")).is_empty());

    // Cancelled after the first file: what finished is indexed, the rest is left for later.
    let cancel = AtomicBool::new(false);
    let r = lib
        .ingest(
            &src,
            &IngestOptions::default(),
            &|p| {
                if p.done >= 1 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
            &cancel,
        )
        .unwrap();
    assert!(r.cancelled);
    assert!(r.added >= 1 && r.added < n, "{}", r.added);
    let indexed = lib.frames(&FrameQuery::default()).unwrap();
    assert_eq!(indexed.len(), r.added);
    assert_eq!(image_files(&lib.root().join("targets")).len(), r.added);

    let rest = ingest(&lib, &src, &IngestOptions::default());
    assert!(!rest.cancelled);
    assert_eq!((rest.added, rest.skipped_duplicates), (n - r.added, r.added));
    assert_eq!(lib.targets().unwrap()[0].frame_count as usize, n);
}

#[test]
fn reopen_keeps_library_and_rejects_bad_input() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = Library::open(tmp.path()).unwrap();
    let id = lib.id().to_owned();
    assert_eq!(id.len(), 32);
    for d in ["targets", "calibration", "projects", "cache", "gear"] {
        assert!(tmp.path().join(d).is_dir());
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(tmp.path().join("library.json")).unwrap()).unwrap();
    assert_eq!(manifest["schema"], "astro-app/library@1");
    drop(lib);
    let lib = Library::open(tmp.path()).unwrap();
    assert_eq!(lib.id(), id);
    assert!(lib.set_status(1, FrameStatus::Accepted, None).is_err());
    assert!(lib.frame(1).unwrap().is_none());
    assert!(
        lib.ingest(&tmp.path().join("missing"), &IngestOptions::default(), &no_progress, &AtomicBool::new(false))
            .is_err()
    );
    // Ingesting the library into itself finds nothing new.
    let r = ingest(&lib, tmp.path(), &IngestOptions::default());
    assert_eq!(r.added + r.skipped_duplicates + r.failed.len(), 0);
    assert_eq!(lib.stack_dir("M 42"), tmp.path().join("projects").join("m-42").join("stacks"));
    assert_eq!(lib.master_dir("nikon-d5600"), tmp.path().join("calibration").join("nikon-d5600").join("masters"));

    // A broken file is reported, not fatal.
    let src = tmp.path().join("inbox");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("broken.fits"), b"SIMPLE  = garbage").unwrap();
    write_frame(&src.join("ok.fits"), &meta(Some(FrameKind::Light), Some("M42"), None), 1);
    let r = ingest(&lib, &src, &IngestOptions::default());
    assert_eq!(r.added, 1);
    assert_eq!(r.failed.len(), 1);
    assert!(r.failed[0].0.ends_with("broken.fits"));
    assert!(src.join("broken.fits").is_file());
}
