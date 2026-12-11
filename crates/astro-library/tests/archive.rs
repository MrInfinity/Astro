//! Archive / restore of raw frames, and the schema 1 → 2 migration.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use astro_core::synth::{ExposureSpec, SensorModel, SkyModel, StarFieldParams, random_star_field, render};
use astro_core::{CfaPattern, FrameKind, FrameMeta, Header};
use astro_io::{SampleFormat, WriteOptions};
use astro_library::{
    ArchiveMode, ArchiveProgress, FrameQuery, FrameStatus, INDEX_FILE, IngestOptions, Library, sidecar_path,
};

const W: usize = 64;
const H: usize = 48;

fn write_frame(path: &Path, kind: FrameKind, object: Option<&str>, seed: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let sensor = SensorModel { hot_pixel_fraction: 0.0, ..SensorModel::dslr_like(W, H) };
    let stars = random_star_field(&StarFieldParams::for_sensor(W, H, 0.0, 5, seed));
    let img = render(&sensor, &SkyModel::default(), &stars, &ExposureSpec::light(60.0, seed));
    let meta = FrameMeta {
        kind: Some(kind),
        object: object.map(str::to_owned),
        date_obs: Some("2026-12-09T03:00:00".into()),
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

/// A library with 3 lights of M42 and one dark.
fn setup(tmp: &Path) -> Library {
    let src = tmp.join("card");
    for i in 0..3 {
        write_frame(&src.join(format!("L_{i}.fits")), FrameKind::Light, Some("M42"), i + 1);
    }
    write_frame(&src.join("D_0.fits"), FrameKind::Dark, None, 9);
    let lib = Library::open(&tmp.join("lib")).unwrap();
    let r = lib.ingest(&src, &IngestOptions::default(), &|_| {}, &AtomicBool::new(false)).unwrap();
    assert_eq!(r.added, 4);
    lib
}

fn no_progress(_: ArchiveProgress) {}

fn lights(lib: &Library) -> Vec<astro_library::Frame> {
    lib.frames(&FrameQuery { kind: Some(FrameKind::Light), ..Default::default() }).unwrap()
}

fn rel(lib: &Library, p: &Path) -> PathBuf {
    p.strip_prefix(lib.root()).unwrap().to_path_buf()
}

#[test]
fn archive_and_restore_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = setup(tmp.path());
    let archive = tmp.path().join("archive");
    let before = lights(&lib);
    let target = lib.targets().unwrap()[0].clone();
    // A preview made before archiving keeps working from the cache.
    let preview = lib.preview_jpeg(before[0].id, 32).unwrap();

    let cancel = AtomicBool::new(false);
    let r = lib.archive_target_raws(target.id, &archive, ArchiveMode::Move, &no_progress, &cancel).unwrap();
    assert_eq!((r.moved, r.unchanged, r.failed.len()), (3, 0, 0), "{r:?}");
    assert!(r.bytes > 0);

    let after = lights(&lib);
    for (b, a) in before.iter().zip(&after) {
        let rel = rel(&lib, &b.path);
        let archived = archive.join(&rel);
        // Library copy gone, archive copy present with the same relative layout and content.
        assert!(!b.path.exists());
        assert!(archived.is_file());
        assert!(sidecar_path(&b.path).is_file(), "sidecar stays in the library");
        assert_eq!(a.id, b.id);
        assert_eq!(a.archived_path.as_deref(), Some(archived.as_path()));
        // Readers (previews, stack plans built from Frame::path) get the archive path.
        assert_eq!(a.path, archived);
        assert!(a.is_archived());
        let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(sidecar_path(&b.path)).unwrap()).unwrap();
        assert_eq!(doc["archived_path"], archived.display().to_string());
    }
    // The dark was not touched.
    let dark = &lib.frames(&FrameQuery { kind: Some(FrameKind::Dark), ..Default::default() }).unwrap()[0];
    assert!(dark.path.starts_with(lib.root()) && dark.archived_path.is_none());

    // Listings report archived frames; review still works.
    let t = lib.targets().unwrap().into_iter().find(|t| t.id == target.id).unwrap();
    assert_eq!((t.frame_count, t.archived_count), (3, 3));
    assert_eq!(lib.sessions(Some(target.id)).unwrap()[0].archived_count, 3);
    lib.set_status(after[0].id, FrameStatus::Rejected, Some("clouds")).unwrap();
    assert_eq!(lib.frame(after[0].id).unwrap().unwrap().status, FrameStatus::Rejected);
    assert_eq!(lib.preview_jpeg(after[0].id, 32).unwrap(), preview);
    // A new preview size is rendered from the archive.
    assert!(lib.preview_jpeg(after[1].id, 24).unwrap().is_file());

    // Archiving again changes nothing; a reindex keeps the archive locations.
    let again = lib.archive_target_raws(target.id, &archive, ArchiveMode::Move, &no_progress, &cancel).unwrap();
    assert_eq!((again.moved, again.unchanged), (0, 3));
    assert_eq!(lib.reindex().unwrap(), 4);
    let reindexed = lights(&lib);
    assert_eq!(reindexed.iter().filter(|f| f.is_archived()).count(), 3);
    assert!(reindexed.iter().any(|f| f.status == FrameStatus::Rejected));

    // Restore moves everything back.
    let t = lib.targets().unwrap()[0].id;
    let r = lib.restore_target_raws(t, &no_progress, &cancel).unwrap();
    assert_eq!((r.moved, r.failed.len()), (3, 0), "{r:?}");
    for (b, a) in before.iter().zip(lights(&lib)) {
        assert!(b.path.is_file());
        assert_eq!(a.path, b.path);
        assert!(a.archived_path.is_none());
        assert!(!archive.join(rel(&lib, &b.path)).exists());
        let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(sidecar_path(&b.path)).unwrap()).unwrap();
        assert!(doc.get("archived_path").is_none());
    }
    assert_eq!(lib.targets().unwrap()[0].archived_count, 0);
}

#[test]
fn copy_mode_keeps_library_copy_and_move_finishes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = setup(tmp.path());
    let archive = tmp.path().join("archive");
    let session = lib.sessions(None).unwrap()[0].id;
    let cancel = AtomicBool::new(false);
    let r = lib.archive_session_raws(session, &archive, ArchiveMode::Copy, &no_progress, &cancel).unwrap();
    assert_eq!(r.moved, 3);
    for f in lights(&lib) {
        // Both copies exist; reads prefer the library copy.
        assert!(f.path.starts_with(lib.root()) && f.path.is_file());
        assert!(f.archived_path.as_ref().unwrap().is_file());
    }
    // Moving now only verifies the archive copies and removes the library copies (this is also
    // how an archive interrupted between "recorded" and "deleted" is finished).
    let r = lib.archive_session_raws(session, &archive, ArchiveMode::Move, &no_progress, &cancel).unwrap();
    assert_eq!((r.moved, r.bytes), (3, 0));
    assert!(lights(&lib).iter().all(|f| f.path.starts_with(&archive)));
}

#[test]
fn archive_never_loses_data() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = setup(tmp.path());
    let archive = tmp.path().join("archive");
    let frames = lights(&lib);
    let cancel = AtomicBool::new(false);

    // A different file already at the archive path: that frame fails, its data stays put.
    let clash = archive.join(rel(&lib, &frames[0].path));
    std::fs::create_dir_all(clash.parent().unwrap()).unwrap();
    std::fs::write(&clash, b"something else").unwrap();
    // The same content already there (an earlier interrupted copy that completed): reused.
    let done = archive.join(rel(&lib, &frames[1].path));
    std::fs::copy(&frames[1].path, &done).unwrap();

    let q = FrameQuery { kind: Some(FrameKind::Light), ..Default::default() };
    let r = lib.archive_frames(&q, &archive, ArchiveMode::Move, &no_progress, &cancel).unwrap();
    assert_eq!((r.moved, r.failed.len()), (2, 1), "{r:?}");
    assert!(r.failed[0].1.contains("different file"), "{r:?}");
    assert!(frames[0].path.is_file(), "failed frame keeps its library copy");
    assert_eq!(std::fs::read(&clash).unwrap(), b"something else");
    assert!(lib.frame(frames[0].id).unwrap().unwrap().archived_path.is_none());
    // No temporary files left behind.
    let leftovers: Vec<_> = walk(&archive).into_iter().filter(|p| p.to_string_lossy().contains(".copying")).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // Archive offline: the frame still lists (pointing at the archive), restore reports it.
    std::fs::rename(&archive, tmp.path().join("archive-offline")).unwrap();
    let f = lib.frame(frames[1].id).unwrap().unwrap();
    assert!(f.is_archived() && !f.path.exists());
    let r = lib.restore_frames(&q, &no_progress, &cancel).unwrap();
    assert_eq!((r.moved, r.unchanged, r.failed.len()), (0, 1, 2), "{r:?}");
    assert!(r.failed.iter().all(|(_, e)| e.contains("not reachable")));
    // Back online: restore succeeds.
    std::fs::rename(tmp.path().join("archive-offline"), &archive).unwrap();
    let r = lib.restore_frames(&q, &no_progress, &cancel).unwrap();
    assert_eq!(r.moved, 2);
    assert!(frames.iter().all(|f| f.path.is_file()));

    // The archive must not be inside the library.
    let inside = lib.root().join("archive");
    assert!(lib.archive_frames(&q, &inside, ArchiveMode::Move, &no_progress, &cancel).is_err());
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() { out.extend(walk(&p)) } else { out.push(p) }
    }
    out
}

#[test]
fn schema_1_index_is_upgraded_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = setup(tmp.path());
    let root = lib.root().to_path_buf();
    let ids: Vec<i64> = lib.frames(&FrameQuery::default()).unwrap().iter().map(|f| f.id).collect();
    drop(lib);
    // Turn the index back into a version 1 database (as written by the previous release).
    {
        let conn = rusqlite::Connection::open(root.join(INDEX_FILE)).unwrap();
        conn.execute_batch(
            "ALTER TABLE frame DROP COLUMN archived_path; DROP TABLE file_hash; PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let lib = Library::open(&root).unwrap();
    // Migrated without a rebuild: ids are unchanged.
    let after: Vec<i64> = lib.frames(&FrameQuery::default()).unwrap().iter().map(|f| f.id).collect();
    assert_eq!(after, ids);
    let conn = rusqlite::Connection::open(root.join(INDEX_FILE)).unwrap();
    let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, 2);
    // The new column and cache work.
    let r = lib
        .archive_frames(
            &FrameQuery { kind: Some(FrameKind::Dark), ..Default::default() },
            &tmp.path().join("archive"),
            ArchiveMode::Move,
            &no_progress,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(r.moved, 1);
    lib.store_hashes(&[("x".into(), astro_library::CachedHash { size: 1, mtime_ns: 2, sha256: "ab".into() })]).unwrap();
    assert_eq!(lib.cached_hashes().unwrap()["x"].sha256, "ab");
}

#[test]
fn refresh_adds_copied_files_and_keeps_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let a = setup(&tmp.path().join("a"));
    let b = Library::open(&tmp.path().join("b")).unwrap();
    // Copy the target folder by hand (as a sync or a manual copy would).
    for f in a.library_files().unwrap() {
        if f.rel.starts_with("targets/") {
            let dest = b.root().join(&f.rel);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::copy(&f.path, dest).unwrap();
        }
    }
    let dark = b.root().join("calibration");
    assert_eq!(b.refresh().unwrap(), 3);
    assert!(dark.is_dir());
    let ids: Vec<i64> = b.frames(&FrameQuery::default()).unwrap().iter().map(|f| f.id).collect();
    assert_eq!(b.refresh().unwrap(), 0);
    let again: Vec<i64> = b.frames(&FrameQuery::default()).unwrap().iter().map(|f| f.id).collect();
    assert_eq!(ids, again);
    assert_eq!(b.targets().unwrap()[0].name, "M42");
    assert_eq!(b.sessions(None).unwrap().len(), 1);
}
