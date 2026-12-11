//! Ingest: scan a folder, deduplicate by content hash, classify, place files into the library
//! layout with sidecars, and index them.
//!
//! Per-file work (read, hash, decode, analyze, place, write sidecar) runs in parallel on the
//! rayon pool. Target/session documents and the index are written afterwards, sequentially and
//! in one transaction.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use astro_core::FrameKind;
use astro_io::{FileFormat, ImageFile};
use astro_stars::{DetectOptions, detect};
use rayon::prelude::*;

use crate::classify::{camera_id, kind_from_path, night, slugify};
use crate::error::{LibraryError, Result, io_err};
use crate::fsutil::{place_file, to_rel, unplace_file, walk_files};
use crate::sidecar::{FRAME_SCHEMA, FrameDoc, SESSION_SCHEMA, SessionDoc, TARGET_SCHEMA, TargetDoc};
use crate::sidecar::{read_json, sidecar_path, write_json};
use crate::{FrameStatus, IngestOptions, IngestProgress, IngestReport, db, now_utc};

/// Folder (under `calibration/<camera>/`) holding raw calibration frames of `kind`.
pub fn calibration_folder(kind: FrameKind) -> &'static str {
    match kind {
        FrameKind::Bias => "bias",
        FrameKind::Dark => "darks",
        FrameKind::Flat => "flats",
        FrameKind::DarkFlat => "darkflats",
        FrameKind::Light => "lights",
    }
}

/// Where a light frame's target and session live.
#[derive(Clone, Debug)]
struct LightPlace {
    target_slug: String,
    target_name: String,
    ra_deg: Option<f64>,
    dec_deg: Option<f64>,
    /// `targets/<slug>/sessions/<night>_<site>`.
    session_rel: String,
}

/// One file imported to disk, waiting to be indexed.
struct Imported {
    rel: String,
    doc: FrameDoc,
    light: Option<LightPlace>,
}

enum Outcome {
    Imported(Box<Imported>),
    Duplicate,
    Failed(String),
    Cancelled,
}

/// Shared, read-only context of one ingest run.
struct Ctx<'a> {
    root: &'a Path,
    opts: &'a IngestOptions,
    known: &'a HashSet<String>,
    seen: Mutex<HashSet<String>>,
    cancel: &'a AtomicBool,
}

/// Image files below `source` (or `source` itself when it is a file), skipping hidden folders
/// and the library's own folders.
pub fn scan(source: &Path, root: &Path) -> Result<Vec<PathBuf>> {
    let meta = std::fs::metadata(source).map_err(io_err(source))?;
    if meta.is_file() {
        return Ok(if FileFormat::from_path(source).is_some() { vec![source.to_path_buf()] } else { Vec::new() });
    }
    let canonical = |p: &Path| std::fs::canonicalize(p).ok();
    let skip: Vec<PathBuf> = std::iter::once(root.to_path_buf())
        .chain(["targets", "calibration", "projects", "cache", "gear"].iter().map(|d| root.join(d)))
        .filter_map(|p| canonical(&p))
        .collect();
    let skip_dir = |d: &Path| canonical(d).is_some_and(|c| skip.contains(&c));
    let files = walk_files(source, &skip_dir)?;
    Ok(files.into_iter().filter(|p| FileFormat::from_path(p).is_some()).collect())
}

fn decode(path: &Path, bytes: &[u8]) -> Result<ImageFile> {
    let file = match FileFormat::from_path(path) {
        Some(FileFormat::Fits) => astro_io::fits::read(bytes)?,
        Some(FileFormat::Xisf) => astro_io::xisf::read(bytes)?,
        Some(FileFormat::Raw) => astro_io::raw::read(bytes)?,
        None => return Err(LibraryError::Invalid(format!("{}: not an image file", path.display()))),
    };
    Ok(file)
}

fn process_one(ctx: &Ctx<'_>, src: &Path) -> Outcome {
    if ctx.cancel.load(Ordering::Relaxed) {
        return Outcome::Cancelled;
    }
    match import_one(ctx, src) {
        Ok(Some(imported)) => Outcome::Imported(Box::new(imported)),
        Ok(None) => Outcome::Duplicate,
        Err(e) => Outcome::Failed(e.to_string()),
    }
}

/// Import one file; `Ok(None)` for a duplicate.
fn import_one(ctx: &Ctx<'_>, src: &Path) -> Result<Option<Imported>> {
    let bytes = std::fs::read(src).map_err(io_err(src))?;
    let hash = blake3::hash(&bytes).to_hex().to_string();
    if ctx.known.contains(&hash) || !ctx.seen.lock().unwrap_or_else(|e| e.into_inner()).insert(hash.clone()) {
        return Ok(None);
    }
    let file = decode(src, &bytes)?;
    drop(bytes);
    let meta = file.meta();
    let opts = ctx.opts;
    let kind = opts.kind.or(meta.kind).or_else(|| kind_from_path(src)).unwrap_or(FrameKind::Light);
    let camera = camera_id(meta.instrument.as_deref(), &file.header);
    let local = file.header.get_str("DATE-LOC").map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let utc = meta.date_obs.clone();
    let mtime = std::fs::metadata(src).and_then(|m| m.modified()).ok();
    let night = night(local.as_deref(), utc.as_deref(), meta.site_lon, mtime);
    let quality = (opts.analyze && kind == FrameKind::Light)
        .then(|| detect(&file.image, meta.cfa, &DetectOptions::default()).quality);
    let dims =
        |v: usize| u32::try_from(v).map_err(|_| LibraryError::Invalid(format!("{}: image too large", src.display())));
    let (width, height) = (dims(file.image.width())?, dims(file.image.height())?);
    let cfa = if file.image.channels() == 1 { meta.cfa } else { None };

    let (dir_rel, light) = if kind == FrameKind::Light {
        let target_name = opts
            .target
            .clone()
            .or_else(|| meta.object.clone())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_owned());
        let target_slug = slugify(&target_name, "unknown");
        let site = opts.site.as_deref().map_or_else(|| "site".to_owned(), |s| slugify(s, "site"));
        let session_rel = format!("targets/{target_slug}/sessions/{night}_{site}");
        let filter = meta.filter.as_deref().map_or_else(|| "nofilter".to_owned(), |f| slugify(f, "nofilter"));
        let place = LightPlace {
            target_slug,
            target_name,
            ra_deg: meta.ra_deg,
            dec_deg: meta.dec_deg,
            session_rel: session_rel.clone(),
        };
        (format!("{session_rel}/lights/{filter}"), Some(place))
    } else {
        (format!("calibration/{camera}/{}/{night}", calibration_folder(kind)), None)
    };

    let name = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| LibraryError::Invalid(format!("{}: file name is not valid UTF-8", src.display())))?;
    let dir = crate::fsutil::from_rel(ctx.root, &dir_rel);
    let dest = place_file(src, &dir, name, &hash, opts.mode)?;
    let doc = FrameDoc {
        schema: FRAME_SCHEMA.to_owned(),
        hash,
        kind,
        camera,
        night,
        utc,
        local,
        width,
        height,
        cfa,
        meta,
        quality,
        status: FrameStatus::Pending,
        reject_reason: None,
        original_path: Some(src.display().to_string()),
        imported_utc: Some(now_utc()),
        archived_path: None,
        extra: Default::default(),
    };
    let rel = to_rel(ctx.root, &dest);
    let written = match &rel {
        Some(_) => write_json(&sidecar_path(&dest), &doc),
        None => Err(LibraryError::Invalid(format!("{}: path is not valid UTF-8", dest.display()))),
    };
    if let Err(e) = written {
        unplace_file(src, &dest, opts.mode);
        return Err(e);
    }
    Ok(rel.map(|rel| Imported { rel, doc, light }))
}

/// Create `target.json` if missing, or fill in coordinates it lacks. Returns the target name.
pub fn ensure_target_doc(root: &Path, slug: &str, name: &str, ra: Option<f64>, dec: Option<f64>) -> Result<TargetDoc> {
    let path = root.join("targets").join(slug).join("target.json");
    if path.exists() {
        let mut doc: TargetDoc = read_json(&path)?;
        if (doc.ra_deg.is_none() && ra.is_some()) || (doc.dec_deg.is_none() && dec.is_some()) {
            doc.ra_deg = doc.ra_deg.or(ra);
            doc.dec_deg = doc.dec_deg.or(dec);
            write_json(&path, &doc)?;
        }
        Ok(doc)
    } else {
        let doc = TargetDoc {
            schema: TARGET_SCHEMA.to_owned(),
            name: name.to_owned(),
            ra_deg: ra,
            dec_deg: dec,
            extra: Default::default(),
        };
        write_json(&path, &doc)?;
        Ok(doc)
    }
}

/// Run an ingest. The caller holds the library's ingest lock.
pub fn run(
    lib: &crate::Library,
    source: &Path,
    opts: &IngestOptions,
    progress: &(dyn Fn(IngestProgress) + Sync),
    cancel: &AtomicBool,
) -> Result<IngestReport> {
    let root = lib.root();
    let files = scan(source, root)?;
    let known: HashSet<String> = lib.with_conn(|c| {
        let mut stmt = c.prepare("SELECT hash FROM frame")?;
        let hashes = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(hashes)
    })?;
    let total = files.len();
    progress(IngestProgress { done: 0, total, current: String::new() });

    let ctx = Ctx { root, opts, known: &known, seen: Mutex::new(HashSet::new()), cancel };
    let done = AtomicUsize::new(0);
    let outcomes: Vec<Outcome> = files
        .par_iter()
        .map(|src| {
            let outcome = process_one(&ctx, src);
            if !matches!(outcome, Outcome::Cancelled) {
                let done = done.fetch_add(1, Ordering::Relaxed) + 1;
                progress(IngestProgress { done, total, current: src.display().to_string() });
            }
            outcome
        })
        .collect();

    let mut report = IngestReport::default();
    let mut imported = Vec::new();
    for (src, outcome) in files.iter().zip(outcomes) {
        match outcome {
            Outcome::Imported(i) => imported.push(*i),
            Outcome::Duplicate => report.skipped_duplicates += 1,
            Outcome::Failed(e) => report.failed.push((src.display().to_string(), e)),
            Outcome::Cancelled => report.cancelled = true,
        }
    }

    // Target and session documents (first file of each wins for names and coordinates).
    let mut targets: BTreeMap<String, TargetDoc> = BTreeMap::new();
    let mut sessions: BTreeMap<String, (String, SessionDoc)> = BTreeMap::new();
    for i in &imported {
        let Some(p) = &i.light else { continue };
        if let Some(doc) = targets.get_mut(&p.target_slug) {
            doc.ra_deg = doc.ra_deg.or(p.ra_deg);
            doc.dec_deg = doc.dec_deg.or(p.dec_deg);
        } else {
            let doc = TargetDoc {
                schema: TARGET_SCHEMA.to_owned(),
                name: p.target_name.clone(),
                ra_deg: p.ra_deg,
                dec_deg: p.dec_deg,
                extra: Default::default(),
            };
            targets.insert(p.target_slug.clone(), doc);
        }
        sessions.entry(p.session_rel.clone()).or_insert_with(|| {
            let doc = SessionDoc {
                schema: SESSION_SCHEMA.to_owned(),
                date: i.doc.night.clone(),
                site: opts.site.clone(),
                extra: Default::default(),
            };
            (p.target_slug.clone(), doc)
        });
    }
    for (slug, doc) in &mut targets {
        *doc = ensure_target_doc(root, slug, &doc.name, doc.ra_deg, doc.dec_deg)?;
    }
    for (rel, (_, doc)) in &mut sessions {
        let path = crate::fsutil::from_rel(root, rel).join("session.json");
        if path.exists() {
            *doc = read_json(&path)?;
        } else {
            write_json(&path, doc)?;
        }
    }

    // Index everything in one transaction.
    lib.with_conn_mut(|conn| {
        let tx = conn.transaction()?;
        let mut target_ids = BTreeMap::new();
        for (slug, doc) in &targets {
            target_ids.insert(slug.clone(), db::upsert_target(&tx, slug, &doc.name, doc.ra_deg, doc.dec_deg)?);
        }
        let mut session_ids = BTreeMap::new();
        for (rel, (slug, doc)) in &sessions {
            let id = db::upsert_session(&tx, target_ids[slug], &doc.date, doc.site.as_deref(), rel)?;
            session_ids.insert(rel.clone(), id);
        }
        for i in &imported {
            let (session_id, target_id) = match &i.light {
                Some(p) => (Some(session_ids[&p.session_rel]), Some(target_ids[&p.target_slug])),
                None => (None, None),
            };
            let row = db::FrameRow { session_id, target_id, rel_path: &i.rel, doc: &i.doc };
            report.frames.push(db::insert_frame(&tx, &row)?);
        }
        tx.commit()?;
        report.sessions = session_ids.into_values().collect();
        Ok(())
    })?;
    report.added = report.frames.len();
    report.sessions.sort_unstable();
    Ok(report)
}
