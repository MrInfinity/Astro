//! Archive: move raw frames out of the library into an archive folder (any path or SMB share),
//! keeping the same relative layout, and bring them back.
//!
//! Sidecars, cached previews and index rows stay in the library, so browsing and review keep
//! working. Every transfer is copy → verify (size and BLAKE3 content hash against the index) →
//! record the new location in the sidecar and the index → delete the source. An interruption at
//! any point leaves at least one complete, verified copy, and running the operation again
//! finishes the job.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::error::{LibraryError, Result, io_err};
use crate::fsutil::from_rel;
use crate::sidecar::{FRAME_SCHEMA, FrameDoc, check_schema, read_json, sidecar_path, write_json};
use crate::{FrameKind, FrameQuery, Library, lock};

/// What happens to the library copy of an archived frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveMode {
    /// Copy to the archive, verify, then delete the library copy (frees the space).
    #[default]
    Move,
    /// Copy to the archive and verify; keep the library copy too (a verified backup).
    Copy,
}

/// Progress of an archive or restore run, reported after each frame.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveProgress {
    pub done: usize,
    pub total: usize,
    /// Library-relative path of the frame just processed (empty for the initial report).
    pub current: String,
}

/// Outcome of an archive or restore run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveReport {
    /// Frames archived (or restored) by this run.
    pub moved: usize,
    /// Frames that needed nothing (already archived, or not archived when restoring).
    pub unchanged: usize,
    /// Bytes copied.
    pub bytes: u64,
    /// `(library-relative path, error message)` of frames that could not be processed; their
    /// data is untouched.
    pub failed: Vec<(String, String)>,
    /// True when the run stopped early because the cancel flag was set.
    pub cancelled: bool,
}

/// One frame to process.
struct Item {
    rel: String,
    hash: String,
    archived: Option<String>,
}

enum Done {
    Moved(u64),
    Unchanged,
}

/// BLAKE3 hash (hex) and size of a file, streamed.
fn hash_file(path: &Path) -> Result<(String, u64)> {
    let file = std::fs::File::open(path).map_err(io_err(path))?;
    let mut h = blake3::Hasher::new();
    h.update_reader(std::io::BufReader::with_capacity(1 << 20, file)).map_err(io_err(path))?;
    let size = h.count();
    Ok((h.finalize().to_hex().to_string(), size))
}

/// True when `path` holds exactly the content with BLAKE3 hash `hash`.
fn verify(path: &Path, hash: &str) -> Result<bool> {
    Ok(hash_file(path)?.0 == hash)
}

/// Copy `src` to `dest` through a hidden temporary sibling, verify it against `hash`, then
/// rename it into place. Returns the bytes copied. `dest` must not exist.
fn copy_verified(src: &Path, dest: &Path, hash: &str) -> Result<u64> {
    let dir = dest.parent().ok_or_else(|| LibraryError::Invalid(format!("{}: no parent folder", dest.display())))?;
    std::fs::create_dir_all(dir).map_err(io_err(dir))?;
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.copying", std::process::id()));
    let result = (|| {
        let bytes = std::fs::copy(src, &tmp).map_err(io_err(src))?;
        let (got, size) = hash_file(&tmp)?;
        if got != hash {
            return Err(LibraryError::Invalid(format!(
                "{}: copy does not match the indexed content hash ({size} bytes copied)",
                dest.display()
            )));
        }
        if dest.exists() {
            return Err(LibraryError::Invalid(format!("{} appeared during the copy", dest.display())));
        }
        std::fs::rename(&tmp, dest).map_err(io_err(dest))?;
        Ok(bytes)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// `root` joined with a `/`-separated relative path.
fn join_rel(root: &Path, rel: &str) -> PathBuf {
    from_rel(root, rel)
}

impl Library {
    /// Archive the raw frames matching `q`: copy each to `archive_root/<same relative path>`,
    /// verify it, record the archive location (sidecar `archived_path` and index), and with
    /// [`ArchiveMode::Move`] delete the library copy. `archive_root` may be any folder,
    /// including an SMB share (`\\server\share\astro-archive`).
    ///
    /// Frames already archived are left alone, except that [`ArchiveMode::Move`] deletes a
    /// leftover library copy after verifying the archived one (finishing an interrupted move).
    /// An existing archive file with the right content is reused; one with different content is
    /// a per-frame failure. Archived frames stay listed; [`crate::Frame::path`] points at the
    /// archive once the library copy is gone.
    pub fn archive_frames(
        &self,
        q: &FrameQuery,
        archive_root: &Path,
        mode: ArchiveMode,
        progress: &(dyn Fn(ArchiveProgress) + Sync),
        cancel: &AtomicBool,
    ) -> Result<ArchiveReport> {
        let archive_root = std::path::absolute(archive_root).map_err(io_err(archive_root))?;
        if archive_root.starts_with(self.root()) {
            return Err(LibraryError::Invalid(format!(
                "archive folder {} must be outside the library {}",
                archive_root.display(),
                self.root().display()
            )));
        }
        self.run_archive(q, progress, cancel, |item| self.archive_one(item, &archive_root, mode))
    }

    /// Archive the light frames of one target (see [`Library::archive_frames`]). Calibration
    /// frames are shared between targets; archive them with [`Library::archive_frames`] and a
    /// `kind`/`camera` query when no target needs them locally any more.
    pub fn archive_target_raws(
        &self,
        target_id: i64,
        archive_root: &Path,
        mode: ArchiveMode,
        progress: &(dyn Fn(ArchiveProgress) + Sync),
        cancel: &AtomicBool,
    ) -> Result<ArchiveReport> {
        let q = FrameQuery { target_id: Some(target_id), kind: Some(FrameKind::Light), ..Default::default() };
        self.archive_frames(&q, archive_root, mode, progress, cancel)
    }

    /// Archive the light frames of one session (see [`Library::archive_frames`]).
    pub fn archive_session_raws(
        &self,
        session_id: i64,
        archive_root: &Path,
        mode: ArchiveMode,
        progress: &(dyn Fn(ArchiveProgress) + Sync),
        cancel: &AtomicBool,
    ) -> Result<ArchiveReport> {
        let q = FrameQuery { session_id: Some(session_id), kind: Some(FrameKind::Light), ..Default::default() };
        self.archive_frames(&q, archive_root, mode, progress, cancel)
    }

    /// Bring archived frames matching `q` back into the library: copy each from its archive
    /// path to its library path (unless a verified library copy is already there), verify,
    /// clear the archive location, then delete the archive copy. Frames that are not archived
    /// count as unchanged.
    pub fn restore_frames(
        &self,
        q: &FrameQuery,
        progress: &(dyn Fn(ArchiveProgress) + Sync),
        cancel: &AtomicBool,
    ) -> Result<ArchiveReport> {
        self.run_archive(q, progress, cancel, |item| self.restore_one(item))
    }

    /// Restore the archived light frames of one target (see [`Library::restore_frames`]).
    pub fn restore_target_raws(
        &self,
        target_id: i64,
        progress: &(dyn Fn(ArchiveProgress) + Sync),
        cancel: &AtomicBool,
    ) -> Result<ArchiveReport> {
        let q = FrameQuery { target_id: Some(target_id), kind: Some(FrameKind::Light), ..Default::default() };
        self.restore_frames(&q, progress, cancel)
    }

    /// Restore the archived light frames of one session (see [`Library::restore_frames`]).
    pub fn restore_session_raws(
        &self,
        session_id: i64,
        progress: &(dyn Fn(ArchiveProgress) + Sync),
        cancel: &AtomicBool,
    ) -> Result<ArchiveReport> {
        let q = FrameQuery { session_id: Some(session_id), kind: Some(FrameKind::Light), ..Default::default() };
        self.restore_frames(&q, progress, cancel)
    }

    fn run_archive(
        &self,
        q: &FrameQuery,
        progress: &(dyn Fn(ArchiveProgress) + Sync),
        cancel: &AtomicBool,
        mut one: impl FnMut(&Item) -> Result<Done>,
    ) -> Result<ArchiveReport> {
        // Archive and restore rewrite sidecars and rows; keep ingest/reindex out meanwhile.
        let _guard = lock(&self.ingest_lock);
        let ids: Vec<i64> = self.frames(q)?.into_iter().map(|f| f.id).collect();
        let total = ids.len();
        progress(ArchiveProgress { done: 0, total, current: String::new() });
        let mut report = ArchiveReport::default();
        for (i, id) in ids.into_iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                break;
            }
            let item = self.with_conn(|c| {
                Ok(c.query_row("SELECT path, hash, archived_path FROM frame WHERE id = ?1", [id], |r| {
                    Ok(Item { rel: r.get(0)?, hash: r.get(1)?, archived: r.get(2)? })
                })
                .optional()?)
            })?;
            let Some(item) = item else { continue };
            match one(&item) {
                Ok(Done::Moved(bytes)) => {
                    report.moved += 1;
                    report.bytes += bytes;
                }
                Ok(Done::Unchanged) => report.unchanged += 1,
                Err(e) => report.failed.push((item.rel.clone(), e.to_string())),
            }
            progress(ArchiveProgress { done: i + 1, total, current: item.rel });
        }
        Ok(report)
    }

    /// Record (or clear) a frame's archive location: sidecar first, then the index row.
    fn set_archived(&self, rel: &str, archived: Option<&Path>) -> Result<()> {
        let archived = archived.map(|p| p.display().to_string());
        self.with_conn(|c| {
            let path = sidecar_path(&from_rel(self.root(), rel));
            let mut doc: FrameDoc = read_json(&path)?;
            check_schema(&path, &doc.schema, FRAME_SCHEMA)?;
            doc.archived_path = archived.clone();
            write_json(&path, &doc)?;
            c.execute("UPDATE frame SET archived_path = ?1 WHERE path = ?2", params![archived, rel])?;
            Ok(())
        })
    }

    fn archive_one(&self, item: &Item, archive_root: &Path, mode: ArchiveMode) -> Result<Done> {
        let local = from_rel(self.root(), &item.rel);
        if let Some(archived) = &item.archived {
            if mode == ArchiveMode::Move && local.is_file() {
                // Finish an interrupted move: the archive copy must still be intact.
                if !verify(Path::new(archived), &item.hash)? {
                    return Err(LibraryError::Invalid(format!(
                        "{archived}: archived copy does not match the indexed content hash"
                    )));
                }
                std::fs::remove_file(&local).map_err(io_err(&local))?;
                return Ok(Done::Moved(0));
            }
            return Ok(Done::Unchanged);
        }
        if !local.is_file() {
            return Err(LibraryError::NotFound(format!("{}: library copy is missing", local.display())));
        }
        let dest = join_rel(archive_root, &item.rel);
        let bytes = if dest.is_file() {
            if !verify(&dest, &item.hash)? {
                return Err(LibraryError::Invalid(format!(
                    "{}: the archive already holds a different file at this path",
                    dest.display()
                )));
            }
            0
        } else {
            copy_verified(&local, &dest, &item.hash)?
        };
        self.set_archived(&item.rel, Some(&dest))?;
        if mode == ArchiveMode::Move {
            std::fs::remove_file(&local).map_err(io_err(&local))?;
        }
        Ok(Done::Moved(bytes))
    }

    fn restore_one(&self, item: &Item) -> Result<Done> {
        let Some(archived) = &item.archived else { return Ok(Done::Unchanged) };
        let archived = PathBuf::from(archived);
        let local = from_rel(self.root(), &item.rel);
        let bytes = if local.is_file() && verify(&local, &item.hash)? {
            0
        } else {
            if local.exists() {
                return Err(LibraryError::Invalid(format!(
                    "{}: a different file is in the way of the restore",
                    local.display()
                )));
            }
            if !archived.is_file() {
                return Err(LibraryError::NotFound(format!("{}: archived copy is not reachable", archived.display())));
            }
            copy_verified(&archived, &local, &item.hash)?
        };
        self.set_archived(&item.rel, None)?;
        // The library copy is verified and recorded; the archive copy is now redundant. A failed
        // delete only leaves an orphan in the archive.
        let _ = std::fs::remove_file(&archived);
        Ok(Done::Moved(bytes))
    }
}
