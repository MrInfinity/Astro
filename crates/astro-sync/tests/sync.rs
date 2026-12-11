//! End-to-end sync: serve one temp library over HTTP on 127.0.0.1 and pull into another.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use astro_core::synth::{ExposureSpec, SensorModel, SkyModel, StarFieldParams, random_star_field, render};
use astro_core::{CfaPattern, FrameKind, FrameMeta, Header};
use astro_io::{SampleFormat, WriteOptions};
use astro_library::{FileRole, FrameQuery, FrameStatus, IngestOptions, Library, NewMaster, NewStack};
use astro_sync::{ManifestFilter, PullOptions, PullProgress, fetch_manifest, pull};
use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn};
use axum::response::Response;

const W: usize = 64;
const H: usize = 48;
const TOKEN: &str = "secret-token";

fn write_frame(path: &Path, kind: FrameKind, object: Option<&str>, date: &str, seed: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let sensor = SensorModel { hot_pixel_fraction: 0.0, ..SensorModel::dslr_like(W, H) };
    let stars = random_star_field(&StarFieldParams::for_sensor(W, H, 0.0, 5, seed));
    let img = render(&sensor, &SkyModel::default(), &stars, &ExposureSpec::light(60.0, seed));
    let meta = FrameMeta {
        kind: Some(kind),
        object: object.map(str::to_owned),
        date_obs: Some(format!("{date}T03:00:00")),
        exposure_s: Some(60.0),
        iso: Some(800),
        cfa: Some(CfaPattern::Rggb),
        instrument: Some("Nikon D5600".into()),
        ..Default::default()
    };
    let mut h = Header::new();
    meta.write_to(&mut h);
    astro_io::write(path, &img, &h, &WriteOptions { format: SampleFormat::U16, ..Default::default() }).unwrap();
}

/// The laptop library: M42 on two nights, NGC 7000 on one, a dark, a master and a stack.
fn laptop(tmp: &Path) -> Library {
    let src = tmp.join("card");
    write_frame(&src.join("a/L_1.fits"), FrameKind::Light, Some("M42"), "2026-11-02", 1);
    write_frame(&src.join("a/L_2.fits"), FrameKind::Light, Some("M42"), "2026-11-02", 2);
    write_frame(&src.join("b/L_3.fits"), FrameKind::Light, Some("M42"), "2026-12-09", 3);
    write_frame(&src.join("b/N_1.fits"), FrameKind::Light, Some("NGC 7000"), "2026-12-09", 4);
    write_frame(&src.join("b/D_1.fits"), FrameKind::Dark, None, "2026-12-09", 5);
    let lib = Library::open(&tmp.join("laptop")).unwrap();
    let r = lib.ingest(&src, &IngestOptions::default(), &|_| {}, &AtomicBool::new(false)).unwrap();
    assert_eq!(r.added, 5, "{r:?}");
    let first = lib.frames(&FrameQuery::default()).unwrap()[0].id;
    lib.set_status(first, FrameStatus::Accepted, None).unwrap();

    let master = lib.master_dir("nikon-d5600").join("master_dark.fits");
    write_frame(&master, FrameKind::Dark, None, "2026-12-09", 6);
    lib.add_master(&NewMaster {
        camera: "nikon-d5600".into(),
        kind: FrameKind::Dark,
        iso: Some(800),
        exposure_s: Some(60.0),
        temp_c: None,
        n_frames: 1,
        path: master,
        recipe_hash: None,
    })
    .unwrap();
    let stack = lib.stack_dir("m42").join("m42.fits");
    write_frame(&stack, FrameKind::Light, Some("M42"), "2026-12-09", 7);
    lib.add_stack(&NewStack {
        target_slug: "m42".into(),
        path: stack,
        recipe_hash: None,
        total_exposure_s: 180.0,
        n_frames: 3,
        stats_json: serde_json::json!({}),
    })
    .unwrap();
    lib
}

async fn require_token(req: Request, next: Next) -> Result<Response, StatusCode> {
    let ok = req.headers().get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"));
    if ok { Ok(next.run(req).await) } else { Err(StatusCode::UNAUTHORIZED) }
}

/// Serve `lib` the way astrod does (nested under /api/v1, behind auth). Returns the base URL and
/// the runtime (dropping it stops the server).
fn serve(lib: Arc<Library>) -> (String, tokio::runtime::Runtime) {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    let app: Router = Router::new().nest("/api/v1", astro_sync::routes(lib)).layer(from_fn(require_token));
    rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/api/v1"), rt)
}

fn opts() -> PullOptions {
    PullOptions { token: Some(TOKEN.into()), ..Default::default() }
}

fn no_progress(_: PullProgress) {}

/// Relative path → bytes of every transferable file.
fn contents(lib: &Library) -> BTreeMap<String, Vec<u8>> {
    lib.library_files().unwrap().into_iter().map(|f| (f.rel, std::fs::read(f.path).unwrap())).collect()
}

/// Index content without ids.
fn index(lib: &Library) -> Vec<String> {
    let mut v: Vec<String> = lib
        .frames(&FrameQuery::default())
        .unwrap()
        .into_iter()
        .map(|f| {
            format!(
                "{} {} {:?} {}",
                f.path.strip_prefix(lib.root()).unwrap().display(),
                f.hash,
                f.kind,
                f.status.as_str()
            )
        })
        .collect();
    v.extend(lib.targets().unwrap().into_iter().map(|t| format!("{} {} {}", t.slug, t.name, t.frame_count)));
    v.extend(lib.sessions(None).unwrap().into_iter().map(|s| format!("{} {}", s.date, s.light_count)));
    v.extend(lib.masters(None).unwrap().into_iter().map(|m| format!("{:?} {}", m.kind, m.camera)));
    v.extend(lib.stacks(None).unwrap().into_iter().map(|s| format!("{} {}", s.target_slug, s.n_frames)));
    v.sort();
    v
}

#[test]
fn pull_copies_library_and_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let src = Arc::new(laptop(tmp.path()));
    let (url, _rt) = serve(src.clone());
    let dst = Library::open(&tmp.path().join("desktop")).unwrap();

    let progress = std::sync::Mutex::new(Vec::new());
    let r = pull(
        &url,
        &opts(),
        &dst,
        &ManifestFilter::default(),
        &|p| progress.lock().unwrap().push(p),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(r.failed.is_empty() && !r.cancelled, "{r:?}");
    let files = contents(&src);
    assert_eq!(r.listed, files.len());
    assert_eq!(r.downloaded, files.len());
    assert_eq!(r.indexed, 5);
    assert_eq!(contents(&dst), files);
    assert_eq!(index(&dst), index(&src));
    let last = progress.lock().unwrap().last().cloned().unwrap();
    assert_eq!((last.files_done, last.bytes_done), (last.files_total, last.bytes_total));
    // No .part files left.
    assert!(!walk(dst.root()).iter().any(|p| p.extension().is_some_and(|e| e == "part")));

    // Nothing to do the second time; the manifest now comes from the hash cache.
    let r = pull(&url, &opts(), &dst, &ManifestFilter::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!((r.downloaded, r.present), (0, files.len()), "{r:?}");

    // A review change on the laptop is kept locally unless metadata overwrite is asked for.
    let id = src.frames(&FrameQuery::default()).unwrap()[1].id;
    src.set_status(id, FrameStatus::Rejected, Some("wind")).unwrap();
    let r = pull(&url, &opts(), &dst, &ManifestFilter::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!((r.downloaded, r.kept_local.len()), (0, 1), "{r:?}");
    let overwrite = PullOptions { overwrite_metadata: true, ..opts() };
    let r = pull(&url, &overwrite, &dst, &ManifestFilter::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!(r.downloaded, 1, "{r:?}");
    assert_eq!(index(&dst), index(&src));

    // Without the token the server refuses.
    let err =
        pull(&url, &PullOptions::default(), &dst, &ManifestFilter::default(), &no_progress, &AtomicBool::new(false))
            .unwrap_err();
    assert!(err.to_string().contains("401"), "{err}");
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() { out.extend(walk(&p)) } else { out.push(p) }
    }
    out
}

#[test]
fn interrupted_pull_resumes() {
    let tmp = tempfile::tempdir().unwrap();
    let src = Arc::new(laptop(tmp.path()));
    let (url, _rt) = serve(src.clone());
    let dst = Library::open(&tmp.path().join("desktop")).unwrap();

    // Cancel once the first file is done.
    let cancel = AtomicBool::new(false);
    let r = pull(
        &url,
        &opts(),
        &dst,
        &ManifestFilter::default(),
        &|p| {
            if p.files_done >= 1 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    )
    .unwrap();
    assert!(r.cancelled, "{r:?}");
    assert_eq!(r.downloaded, 1);
    assert_eq!(r.indexed, 0, "images come first; a frame is indexed once its sidecar arrives");

    // Leave a half-downloaded .part of a not-yet-pulled image, as a dropped connection would.
    let manifest = fetch_manifest(&url, &opts(), &ManifestFilter::default()).unwrap();
    let e = manifest.files.iter().find(|e| e.role == FileRole::Frame && !dst.root().join(&e.path).exists()).unwrap();
    let full = std::fs::read(src.root().join(&e.path)).unwrap();
    let part = dst.root().join(format!("{}.part", e.path));
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, &full[..full.len() / 2]).unwrap();

    let r = pull(&url, &opts(), &dst, &ManifestFilter::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    assert!(r.failed.is_empty() && !r.cancelled, "{r:?}");
    assert_eq!(r.resumed, 1, "{r:?}");
    assert_eq!(r.present, 1);
    assert!(!part.exists());
    assert_eq!(contents(&dst), contents(&src));
    assert_eq!(index(&dst), index(&src));
}

#[test]
fn manifest_filters() {
    let tmp = tempfile::tempdir().unwrap();
    let src = Arc::new(laptop(tmp.path()));
    let (url, _rt) = serve(src.clone());
    let get = |f: ManifestFilter| fetch_manifest(&url, &opts(), &f).unwrap().files;

    let all = get(ManifestFilter::default());
    assert!(all.iter().all(|e| e.sha256.len() == 64 && e.size > 0));
    assert!(!all.iter().any(|e| e.path.starts_with("cache/") || e.path.ends_with(".sqlite")));
    for role in [
        FileRole::Frame,
        FileRole::Sidecar,
        FileRole::Master,
        FileRole::Stack,
        FileRole::TargetDoc,
        FileRole::SessionDoc,
    ] {
        assert!(all.iter().any(|e| e.role == role), "{role:?}");
    }

    let m42 = get(ManifestFilter { target: Some("M42".into()), ..Default::default() });
    assert!(m42.iter().all(|e| e.target.as_deref() == Some("m42")), "{m42:?}");
    assert_eq!(m42.iter().filter(|e| e.role == FileRole::Frame).count(), 3);
    assert!(m42.iter().any(|e| e.role == FileRole::Stack));
    let with_cal = get(ManifestFilter { target: Some("m42".into()), calibration: true, ..Default::default() });
    assert!(with_cal.iter().any(|e| e.kind == Some(FrameKind::Dark) && e.role == FileRole::Frame));
    assert!(with_cal.iter().any(|e| e.role == FileRole::Master));
    assert!(!with_cal.iter().any(|e| e.target.as_deref() == Some("ngc-7000")));

    let recent = get(ManifestFilter { since: Some("2026-12-01".into()), ..Default::default() });
    let frames: Vec<_> = recent.iter().filter(|e| e.role == FileRole::Frame).collect();
    assert_eq!(frames.len(), 3, "{frames:?}");
    assert!(frames.iter().all(|e| e.night.as_deref() >= Some("2026-12-01")));
    assert!(recent.iter().any(|e| e.role == FileRole::TargetDoc));

    // Pull with a filter brings only that subset.
    let dst = Library::open(&tmp.path().join("desktop")).unwrap();
    let f = ManifestFilter { target: Some("M42".into()), since: Some("2026-12-01".into()), ..Default::default() };
    let r = pull(&url, &opts(), &dst, &f, &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!(r.indexed, 1, "{r:?}");
    assert_eq!(dst.targets().unwrap().len(), 1);

    // A bad date is a 400.
    let err = fetch_manifest(&url, &opts(), &ManifestFilter { since: Some("soon".into()), ..Default::default() })
        .unwrap_err();
    assert!(err.to_string().contains("400"), "{err}");
}

#[test]
fn file_ranges() {
    let tmp = tempfile::tempdir().unwrap();
    let src = Arc::new(laptop(tmp.path()));
    let (url, _rt) = serve(src.clone());
    let e = fetch_manifest(&url, &opts(), &ManifestFilter::default())
        .unwrap()
        .files
        .into_iter()
        .find(|e| e.role == FileRole::Frame)
        .unwrap();
    let bytes = std::fs::read(src.root().join(&e.path)).unwrap();
    // A plain client (no pull options): give reqwest a process-wide crypto provider.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::blocking::Client::new();
    let get = |range: Option<&str>| {
        let mut req = client.get(format!("{url}/sync/files/{}", e.sha256)).bearer_auth(TOKEN);
        if let Some(r) = range {
            req = req.header("range", r);
        }
        req.send().unwrap()
    };

    let full = get(None);
    assert_eq!(full.status(), 200);
    assert_eq!(full.headers()["accept-ranges"], "bytes");
    assert_eq!(full.headers()["content-length"], bytes.len().to_string().as_str());
    assert_eq!(full.bytes().unwrap().as_ref(), bytes.as_slice());

    let part = get(Some("bytes=10-19"));
    assert_eq!(part.status(), 206);
    assert_eq!(part.headers()["content-length"], "10");
    assert_eq!(part.headers()["content-range"], format!("bytes 10-19/{}", bytes.len()).as_str());
    assert_eq!(part.bytes().unwrap().as_ref(), &bytes[10..20]);

    let tail = get(Some("bytes=100-"));
    assert_eq!(tail.status(), 206);
    assert_eq!(tail.bytes().unwrap().as_ref(), &bytes[100..]);

    let suffix = get(Some("bytes=-7"));
    assert_eq!(suffix.bytes().unwrap().as_ref(), &bytes[bytes.len() - 7..]);

    let bad = get(Some(&format!("bytes={}-", bytes.len())));
    assert_eq!(bad.status(), 416);
    assert_eq!(bad.headers()["content-range"], format!("bytes */{}", bytes.len()).as_str());

    let missing = client.get(format!("{url}/sync/files/{}", "0".repeat(64))).bearer_auth(TOKEN).send().unwrap();
    assert_eq!(missing.status(), 404);
    let junk = client.get(format!("{url}/sync/files/nothex")).bearer_auth(TOKEN).send().unwrap();
    assert_eq!(junk.status(), 400);
}

#[test]
fn tampered_file_fails_verification() {
    let tmp = tempfile::tempdir().unwrap();
    let src = Arc::new(laptop(tmp.path()));
    let (url, _rt) = serve(src.clone());
    // Hashes get cached by this manifest...
    let manifest = fetch_manifest(&url, &opts(), &ManifestFilter::default()).unwrap();
    let e = manifest.files.iter().find(|e| e.role == FileRole::Frame).unwrap();
    // ...then the file changes on disk without size or mtime changing (bit rot, tampering).
    let path = src.root().join(&e.path);
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&path, &bytes).unwrap();
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(mtime).unwrap();

    let dst = Library::open(&tmp.path().join("desktop")).unwrap();
    let r = pull(&url, &opts(), &dst, &ManifestFilter::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!(r.failed.len(), 1, "{r:?}");
    assert_eq!(r.failed[0].0, e.path);
    assert!(r.failed[0].1.contains("SHA-256 mismatch"), "{r:?}");
    let dest = dst.root().join(&e.path);
    assert!(!dest.exists());
    assert!(!dst.root().join(format!("{}.part", e.path)).exists());
    // Everything else arrived and is indexed; the frame without data is not.
    assert_eq!(r.downloaded, r.listed - 1);
    assert_eq!(r.indexed, 4);
}
