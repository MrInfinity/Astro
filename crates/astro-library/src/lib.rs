//! Folder library, ingest/classification and SQLite index for astro-app.
//!
//! The folder library is the source of truth; `index.sqlite` is a rebuildable index of it
//! (see `docs/DESIGN.md` §1.1, §2.1). Every imported frame, master and stack has a JSON sidecar
//! next to it (`<file>.json`), and [`Library::reindex`] rebuilds the whole index from the
//! sidecars and the folder structure. Copying the library folder to another computer is
//! therefore enough to move it; a missing or outdated index is rebuilt on [`Library::open`].
//!
//! ## Layout
//! ```text
//! <root>/
//!   library.json                     schema "astro-app/library@1", library id
//!   index.sqlite                     rebuildable index (WAL mode)
//!   gear/                            reserved for gear profiles
//!   targets/<target-slug>/
//!     target.json                    name, RA/Dec
//!     sessions/<YYYY-MM-DD>_<site-slug|site>/
//!       session.json                 night, site
//!       lights/<filter-slug|nofilter>/<file> + <file>.json
//!   calibration/<camera-id>/
//!     bias/<night>/<file> + .json    raw calibration frames by kind:
//!     darks/<night>/...              bias, darks, flats, darkflats
//!     flats/<night>/...
//!     darkflats/<night>/...
//!     masters/<file> + .json         master frames (registered with add_master)
//!   projects/<target-slug>/stacks/<file> + .json
//!   cache/previews/<hash>_<max>.jpg  always deletable
//! ```
//!
//! Raw frames can be moved to an archive folder (any path or SMB share) with the same relative
//! layout while sidecars, previews and index rows stay in the library; see
//! [`Library::archive_frames`] and [`Library::restore_frames`].
//!
//! The API is synchronous (rusqlite); async callers should use `spawn_blocking`.

mod archive;
mod classify;
mod db;
mod error;
mod files;
mod fsutil;
mod ingest;
mod reindex;
mod sidecar;
mod types;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

pub use archive::{ArchiveMode, ArchiveProgress, ArchiveReport};
pub use astro_core::{CfaPattern, FrameKind};
pub use astro_stars::FrameQuality;
pub use classify::{kind_from_path, slugify};
pub use error::{LibraryError, Result};
pub use files::{CachedHash, FileRole, LibraryFile};
pub use ingest::calibration_folder;
pub use sidecar::{
    FRAME_SCHEMA, LIBRARY_SCHEMA, MASTER_SCHEMA, SESSION_SCHEMA, STACK_SCHEMA, TARGET_SCHEMA, sidecar_path,
};
pub use types::*;

use error::io_err;
use sidecar::{FrameDoc, LibraryManifest, MasterDoc, StackDoc, check_schema, read_json, write_json};

/// File name of the index database inside the library root.
pub const INDEX_FILE: &str = "index.sqlite";
/// JPEG quality of cached previews.
const PREVIEW_JPEG_QUALITY: u8 = 85;

/// Current UTC time, RFC 3339 with milliseconds (fixed width, so it sorts as text).
pub(crate) fn now_utc() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// An open library folder.
pub struct Library {
    root: PathBuf,
    id: String,
    conn: Mutex<Connection>,
    /// Serializes ingest and reindex (both rewrite large parts of the index and folders).
    ingest_lock: Mutex<()>,
}

impl std::fmt::Debug for Library {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Library").field("root", &self.root).field("id", &self.id).finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding the lock leaves no partial state behind that matters: every
    // multi-step write is a transaction or an atomic file replace.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Library {
    /// Open the library at `root`, creating the folder layout, `library.json` and the index
    /// when missing. A new or outdated index is rebuilt from the sidecars on disk.
    pub fn open(root: &Path) -> Result<Library> {
        let root = std::path::absolute(root).map_err(io_err(root))?;
        for dir in ["targets", "calibration", "projects", "cache", "gear"] {
            let d = root.join(dir);
            std::fs::create_dir_all(&d).map_err(io_err(&d))?;
        }
        let manifest_path = root.join("library.json");
        let manifest = if manifest_path.exists() {
            let m: LibraryManifest = read_json(&manifest_path)?;
            check_schema(&manifest_path, &m.schema, LIBRARY_SCHEMA)?;
            m
        } else {
            let created_utc = now_utc();
            let mut h = blake3::Hasher::new();
            h.update(created_utc.as_bytes());
            h.update(&std::process::id().to_le_bytes());
            h.update(root.as_os_str().as_encoded_bytes());
            let id = h.finalize().to_hex()[..32].to_owned();
            let m = LibraryManifest { schema: LIBRARY_SCHEMA.to_owned(), id, created_utc, extra: Default::default() };
            write_json(&manifest_path, &m)?;
            m
        };
        let mut conn = db::open(&root.join(INDEX_FILE))?;
        if db::migrate(&mut conn)? {
            reindex::reindex(&root, &mut conn)?;
        }
        Ok(Library { root, id: manifest.id, conn: Mutex::new(conn), ingest_lock: Mutex::new(()) })
    }

    /// Absolute path of the library folder.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Library id from `library.json`.
    pub fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        f(&lock(&self.conn))
    }

    pub(crate) fn with_conn_mut<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        f(&mut lock(&self.conn))
    }

    /// Import image files from `source` (a folder, scanned recursively, or a single file).
    ///
    /// * Files whose BLAKE3 hash is already indexed, or repeated within `source`, are skipped.
    /// * Kind: `opts.kind` > header `IMAGETYP` > folder/file-name words (see
    ///   [`kind_from_path`]) > light.
    /// * Lights go to `targets/<target>/sessions/<night>_<site>/lights/<filter>/`, calibration
    ///   frames to `calibration/<camera>/<bias|darks|flats|darkflats>/<night>/`. A taken name
    ///   gets `_<hash prefix>` appended. Each file gets a `<file>.json` sidecar.
    /// * Originals are never modified; only [`ImportMode::Move`] removes them.
    ///
    /// `progress` is called (from worker threads) after each file. When `cancel` becomes true,
    /// files not yet started are left alone and those already imported are indexed; the
    /// report then has `cancelled` set. Per-file problems are listed in `failed`; an `Err` is
    /// returned only when the source cannot be scanned or the index cannot be written (run
    /// [`Library::reindex`] to recover from the latter).
    pub fn ingest(
        &self,
        source: &Path,
        opts: &IngestOptions,
        progress: &(dyn Fn(IngestProgress) + Sync),
        cancel: &AtomicBool,
    ) -> Result<IngestReport> {
        let _guard = lock(&self.ingest_lock);
        let source = std::path::absolute(source).map_err(io_err(source))?;
        ingest::run(self, &source, opts, progress, cancel)
    }

    /// Drop the index content and rebuild it from the sidecars on disk. IDs change; data does
    /// not. Returns the number of frames indexed.
    pub fn reindex(&self) -> Result<usize> {
        let _guard = lock(&self.ingest_lock);
        self.with_conn_mut(|conn| reindex::reindex(&self.root, conn))
    }

    /// Add sidecar-described files found on disk that the index does not know yet (after a
    /// sync pull or a manual copy into the library folder), keeping existing rows and their
    /// ids. Review status and archive location of known frames are refreshed from their
    /// sidecars. Returns the number of frames added. Use [`Library::reindex`] to rebuild from
    /// scratch instead.
    pub fn refresh(&self) -> Result<usize> {
        let _guard = lock(&self.ingest_lock);
        self.with_conn_mut(|conn| reindex::refresh(&self.root, conn))
    }

    /// All targets, by name.
    pub fn targets(&self) -> Result<Vec<Target>> {
        self.with_conn(db::targets)
    }

    /// Sessions of one target, or of all targets, by night.
    pub fn sessions(&self, target_id: Option<i64>) -> Result<Vec<Session>> {
        self.with_conn(|c| db::sessions(c, &self.root, target_id))
    }

    /// Frames matching `q`, ordered by night then path (capture order for sequential names).
    pub fn frames(&self, q: &FrameQuery) -> Result<Vec<Frame>> {
        use rusqlite::types::Value;
        let mut sql = format!("SELECT {} FROM frame f WHERE 1 = 1", db::FRAME_COLS);
        let mut args: Vec<Value> = Vec::new();
        let mut cond = |column: &str, v: Value| {
            args.push(v);
            sql.push_str(&format!(" AND {column} = ?{}", args.len()));
        };
        if let Some(t) = q.target_id {
            cond("f.target_id", Value::Integer(t));
        }
        if let Some(s) = q.session_id {
            cond("f.session_id", Value::Integer(s));
        }
        if let Some(k) = q.kind {
            cond("f.kind", Value::Text(db::kind_str(k).to_owned()));
        }
        if let Some(s) = q.status {
            cond("f.status", Value::Text(s.as_str().to_owned()));
        }
        if let Some(c) = &q.camera {
            cond("f.camera", Value::Text(c.clone()));
        }
        let limit = q.limit.map_or(-1, i64::from);
        let offset = q.offset.map_or(0, i64::from);
        sql.push_str(&format!(" ORDER BY f.night, f.path LIMIT {limit} OFFSET {offset}"));
        self.with_conn(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(args), |r| db::frame_from_row(&self.root, r))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// One frame by id.
    pub fn frame(&self, id: i64) -> Result<Option<Frame>> {
        self.with_conn(|c| Self::frame_in(c, &self.root, id))
    }

    fn frame_in(c: &Connection, root: &Path, id: i64) -> Result<Option<Frame>> {
        let sql = format!("SELECT {} FROM frame f WHERE f.id = ?1", db::FRAME_COLS);
        Ok(c.query_row(&sql, [id], |r| db::frame_from_row(root, r)).optional()?)
    }

    /// Update a frame's sidecar (first, as the source of truth) and then its index row, holding
    /// the index lock so concurrent updates of one frame cannot interleave.
    fn update_frame(
        &self,
        id: i64,
        edit: impl FnOnce(&mut FrameDoc),
        sql: &str,
        args: impl rusqlite::Params,
    ) -> Result<()> {
        self.with_conn(|c| {
            let rel: String = c
                .query_row("SELECT path FROM frame WHERE id = ?1", [id], |r| r.get(0))
                .optional()?
                .ok_or_else(|| LibraryError::NotFound(format!("frame {id}")))?;
            // The sidecar stays in the library even when the frame itself is archived.
            let path = sidecar_path(&fsutil::from_rel(&self.root, &rel));
            let mut doc: FrameDoc = read_json(&path)?;
            check_schema(&path, &doc.schema, FRAME_SCHEMA)?;
            edit(&mut doc);
            write_json(&path, &doc)?;
            c.execute(sql, args)?;
            Ok(())
        })
    }

    /// Set a frame's review status. The reason is kept for rejected frames only.
    pub fn set_status(&self, id: i64, status: FrameStatus, reason: Option<&str>) -> Result<()> {
        let reason = reason.map(str::trim).filter(|r| !r.is_empty() && status == FrameStatus::Rejected);
        self.update_frame(
            id,
            |d| {
                d.status = status;
                d.reject_reason = reason.map(str::to_owned);
            },
            "UPDATE frame SET status = ?1, reject_reason = ?2 WHERE id = ?3",
            params![status.as_str(), reason, id],
        )
    }

    /// Store quality metrics measured for a frame.
    pub fn set_quality(&self, id: i64, q: &FrameQuality) -> Result<()> {
        let stars = i64::try_from(q.stars).unwrap_or(i64::MAX);
        self.update_frame(
            id,
            |d| d.quality = Some(q.clone()),
            "UPDATE frame SET stars = ?1, fwhm = ?2, hfr = ?3, ecc = ?4, bg = ?5, noise = ?6, snr = ?7, score = ?8
             WHERE id = ?9",
            params![stars, q.fwhm, q.hfr, q.eccentricity, q.background, q.noise, q.snr, q.score, id],
        )
    }

    /// Path of a JPEG preview of a frame no larger than `max_dim` on its longest side,
    /// generated on first request and cached under `cache/previews/<hash>_<max_dim>.jpg`.
    pub fn preview_jpeg(&self, id: i64, max_dim: usize) -> Result<PathBuf> {
        if max_dim == 0 {
            return Err(LibraryError::Invalid("preview size must be positive".into()));
        }
        let frame = self.frame(id)?.ok_or_else(|| LibraryError::NotFound(format!("frame {id}")))?;
        let out = self.cache_dir().join("previews").join(format!("{}_{max_dim}.jpg", frame.hash));
        if out.is_file() {
            return Ok(out);
        }
        let file = astro_io::read(&frame.path)?;
        let cfa = frame.cfa.or_else(|| file.meta().cfa);
        let preview = astro_core::preview::auto_preview(&file.image, cfa, max_dim);
        let jpeg = astro_io::export::encode_jpeg(&preview, PREVIEW_JPEG_QUALITY)?;
        fsutil::write_atomic(&out, &jpeg)?;
        Ok(out)
    }

    /// Relative path of an existing file that must lie inside the library.
    fn rel_in_library(&self, path: &Path) -> Result<String> {
        let abs = std::path::absolute(path).map_err(io_err(path))?;
        if !abs.is_file() {
            return Err(LibraryError::NotFound(abs.display().to_string()));
        }
        fsutil::to_rel(&self.root, &abs).ok_or_else(|| {
            LibraryError::Invalid(format!("{} is not inside the library {}", abs.display(), self.root.display()))
        })
    }

    /// Register a master calibration frame (already written inside the library, normally in
    /// [`Library::master_dir`]). Writes `<path>.json`. Registering the same path again
    /// replaces the earlier entry.
    pub fn add_master(&self, m: &NewMaster) -> Result<Master> {
        let rel = self.rel_in_library(&m.path)?;
        let doc = MasterDoc {
            schema: MASTER_SCHEMA.to_owned(),
            camera: m.camera.clone(),
            kind: m.kind,
            iso: m.iso,
            exposure_s: m.exposure_s,
            temp_c: m.temp_c,
            n_frames: m.n_frames,
            recipe_hash: m.recipe_hash.clone(),
            created_utc: now_utc(),
            extra: Default::default(),
        };
        self.with_conn(|c| {
            write_json(&sidecar_path(&fsutil::from_rel(&self.root, &rel)), &doc)?;
            let id = db::insert_master(c, &rel, &doc)?;
            let sql = format!("SELECT {} FROM master WHERE id = ?1", db::MASTER_COLS);
            Ok(c.query_row(&sql, [id], |r| db::master_from_row(&self.root, r))?)
        })
    }

    /// Masters of one camera, or of all cameras; newest first within each camera and kind.
    pub fn masters(&self, camera: Option<&str>) -> Result<Vec<Master>> {
        let sql = format!(
            "SELECT {} FROM master WHERE ?1 IS NULL OR camera = ?1 ORDER BY camera, kind, created_utc DESC, path",
            db::MASTER_COLS
        );
        self.with_conn(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map([camera], |r| db::master_from_row(&self.root, r))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Best master for calibrating a frame:
    /// * same camera and kind;
    /// * same ISO when `iso` is given (masters with unknown ISO do not match);
    /// * for darks and dark flats, exposure within 1 % when `exposure_s` is given (masters with
    ///   unknown exposure do not match);
    /// * when both temperatures are known, within 5 °C; the nearest (to the whole degree) wins,
    ///   and masters with a known temperature rank before those without;
    /// * among equals, the newest.
    pub fn find_master(
        &self,
        camera: &str,
        kind: FrameKind,
        iso: Option<u32>,
        exposure_s: Option<f64>,
        temp_c: Option<f64>,
    ) -> Result<Option<Master>> {
        const MAX_TEMP_DELTA_C: f64 = 5.0;
        const EXPOSURE_TOLERANCE: f64 = 0.01;
        let exposure_matters = matches!(kind, FrameKind::Dark | FrameKind::DarkFlat);
        let best = self
            .masters(Some(camera))?
            .into_iter()
            .filter(|m| m.kind == kind)
            .filter(|m| iso.is_none() || m.iso == iso)
            .filter(|m| match (exposure_s, exposure_matters) {
                (Some(want), true) => {
                    m.exposure_s.is_some_and(|e| (e - want).abs() <= EXPOSURE_TOLERANCE * want.abs().max(1e-6))
                }
                _ => true,
            })
            .filter_map(|m| {
                let delta = match (temp_c, m.temp_c) {
                    (Some(a), Some(b)) => Some((a - b).abs()),
                    _ => None,
                };
                if delta.is_some_and(|d| d > MAX_TEMP_DELTA_C) {
                    return None;
                }
                // Rank: known temperature first, nearest whole degree, then newest.
                let rank = delta.map_or(i64::MAX, |d| d.round() as i64);
                Some((rank, m))
            })
            .min_by(|(ra, a), (rb, b)| ra.cmp(rb).then_with(|| b.created_utc.cmp(&a.created_utc)));
        Ok(best.map(|(_, m)| m))
    }

    /// Register a stack (already written inside the library, normally in
    /// [`Library::stack_dir`]). Writes `<path>.json`. Registering the same path again
    /// replaces the earlier entry.
    pub fn add_stack(&self, s: &NewStack) -> Result<Stack> {
        let rel = self.rel_in_library(&s.path)?;
        let doc = StackDoc {
            schema: STACK_SCHEMA.to_owned(),
            target_slug: s.target_slug.clone(),
            recipe_hash: s.recipe_hash.clone(),
            total_exposure_s: s.total_exposure_s,
            n_frames: s.n_frames,
            stats: s.stats_json.clone(),
            created_utc: now_utc(),
            extra: Default::default(),
        };
        self.with_conn(|c| {
            write_json(&sidecar_path(&fsutil::from_rel(&self.root, &rel)), &doc)?;
            let id = db::insert_stack(c, &rel, &doc)?;
            let sql = format!("SELECT {} FROM stack WHERE id = ?1", db::STACK_COLS);
            Ok(c.query_row(&sql, [id], |r| db::stack_from_row(&self.root, r))?)
        })
    }

    /// Stacks of one target, or all stacks; newest first.
    pub fn stacks(&self, target_id: Option<i64>) -> Result<Vec<Stack>> {
        let sql = format!(
            "SELECT {} FROM stack WHERE ?1 IS NULL OR target_id = ?1 ORDER BY created_utc DESC, path",
            db::STACK_COLS
        );
        self.with_conn(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map([target_id], |r| db::stack_from_row(&self.root, r))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// `projects/<slug>/stacks/` (not created). The argument is re-slugged for safety.
    pub fn stack_dir(&self, target_slug: &str) -> PathBuf {
        self.root.join("projects").join(slugify(target_slug, "unknown")).join("stacks")
    }

    /// `calibration/<camera>/masters/` (not created). The argument is re-slugged for safety.
    pub fn master_dir(&self, camera: &str) -> PathBuf {
        self.root.join("calibration").join(slugify(camera, "unknown-camera")).join("masters")
    }

    /// `cache/`: previews and other regenerable data; safe to delete at any time.
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_is_shareable_across_threads() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Library>();
    }

    #[test]
    fn timestamps_have_fixed_width() {
        let t = now_utc();
        assert_eq!(t.len(), "2026-12-10T12:00:00.000Z".len(), "{t}");
        assert!(t.ends_with('Z'));
    }
}
