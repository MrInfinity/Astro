//! The library's transferable files (for sync manifests) and the SHA-256 cache that makes
//! repeated manifests of large libraries cheap.

use std::collections::HashMap;
use std::path::PathBuf;

use astro_core::FrameKind;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::Library;
use crate::db::{data_path, parse_kind};
use crate::error::Result;
use crate::fsutil::from_rel;

/// What a [`LibraryFile`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileRole {
    /// A raw light or calibration frame.
    Frame,
    /// A master calibration frame.
    Master,
    /// A stacked image.
    Stack,
    /// The JSON sidecar of a frame, master or stack (`<file>.json`); carries the metadata of
    /// the file it describes.
    Sidecar,
    /// `targets/<slug>/target.json`.
    TargetDoc,
    /// `targets/<slug>/sessions/<folder>/session.json`.
    SessionDoc,
}

/// One file of the library that belongs in a copy of it (raw frames, sidecars, masters, stacks,
/// target and session documents; not previews, caches or the index database).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LibraryFile {
    /// Path relative to the library root, `/`-separated.
    pub rel: String,
    /// Where the bytes can be read now: the library path, or the archive path of an archived
    /// frame whose library copy is gone. The file may be missing (e.g. archive offline).
    pub path: PathBuf,
    pub role: FileRole,
    /// Frame or master kind (also on their sidecars).
    pub kind: Option<FrameKind>,
    /// Target slug for lights, stacks and target/session documents.
    pub target: Option<String>,
    /// Session folder (relative path) for lights and session documents.
    pub session: Option<String>,
    /// Observing night (`YYYY-MM-DD`) of frames and sessions.
    pub night: Option<String>,
    /// Camera id of frames and masters.
    pub camera: Option<String>,
    /// BLAKE3 content hash of frames (as in [`crate::Frame::hash`]); `None` for other files.
    pub content_hash: Option<String>,
}

/// A cached SHA-256 of a library file, valid while size and modification time match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedHash {
    pub size: u64,
    /// Modification time, nanoseconds since the Unix epoch.
    pub mtime_ns: i64,
    /// Lower-case hex SHA-256 of the content.
    pub sha256: String,
}

impl Library {
    /// Every file that belongs in a copy of the library, from the index (frames, masters,
    /// stacks, their sidecars, and target/session documents). Sorted by `rel`.
    pub fn library_files(&self) -> Result<Vec<LibraryFile>> {
        let root = self.root();
        let mut out = Vec::new();
        let sidecar_of = |f: &LibraryFile| LibraryFile {
            rel: format!("{}.json", f.rel),
            path: from_rel(root, &format!("{}.json", f.rel)),
            role: FileRole::Sidecar,
            content_hash: None,
            ..f.clone()
        };
        self.with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT f.path, f.archived_path, f.kind, t.slug, s.path, f.night, f.camera, f.hash
                 FROM frame f LEFT JOIN target t ON t.id = f.target_id LEFT JOIN session s ON s.id = f.session_id",
            )?;
            let rows = stmt.query_map([], |r| {
                let rel: String = r.get(0)?;
                let archived: Option<String> = r.get(1)?;
                let kind: String = r.get(2)?;
                Ok(LibraryFile {
                    path: data_path(root, &rel, archived.as_deref()),
                    rel,
                    role: FileRole::Frame,
                    kind: parse_kind(&kind),
                    target: r.get(3)?,
                    session: r.get(4)?,
                    night: r.get(5)?,
                    camera: r.get(6)?,
                    content_hash: r.get(7)?,
                })
            })?;
            for f in rows {
                let f = f?;
                out.push(sidecar_of(&f));
                out.push(f);
            }

            let mut stmt = c.prepare("SELECT path, kind, camera FROM master")?;
            let rows = stmt.query_map([], |r| {
                let rel: String = r.get(0)?;
                let kind: String = r.get(1)?;
                Ok(LibraryFile {
                    path: from_rel(root, &rel),
                    rel,
                    role: FileRole::Master,
                    kind: parse_kind(&kind),
                    target: None,
                    session: None,
                    night: None,
                    camera: r.get(2)?,
                    content_hash: None,
                })
            })?;
            for f in rows {
                let f = f?;
                out.push(sidecar_of(&f));
                out.push(f);
            }

            let mut stmt = c.prepare("SELECT path, target_slug FROM stack")?;
            let rows = stmt.query_map([], |r| {
                let rel: String = r.get(0)?;
                Ok(LibraryFile {
                    path: from_rel(root, &rel),
                    rel,
                    role: FileRole::Stack,
                    kind: None,
                    target: r.get(1)?,
                    session: None,
                    night: None,
                    camera: None,
                    content_hash: None,
                })
            })?;
            for f in rows {
                let f = f?;
                out.push(sidecar_of(&f));
                out.push(f);
            }

            let mut stmt = c.prepare("SELECT slug FROM target")?;
            for slug in stmt.query_map([], |r| r.get::<_, String>(0))? {
                let slug = slug?;
                let rel = format!("targets/{slug}/target.json");
                let path = from_rel(root, &rel);
                if path.is_file() {
                    out.push(LibraryFile {
                        rel,
                        path,
                        role: FileRole::TargetDoc,
                        kind: None,
                        target: Some(slug),
                        session: None,
                        night: None,
                        camera: None,
                        content_hash: None,
                    });
                }
            }

            let mut stmt =
                c.prepare("SELECT s.path, s.date, t.slug FROM session s JOIN target t ON t.id = s.target_id")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?)))?;
            for row in rows {
                let (session, date, slug) = row?;
                let rel = format!("{session}/session.json");
                let path = from_rel(root, &rel);
                if path.is_file() {
                    out.push(LibraryFile {
                        rel,
                        path,
                        role: FileRole::SessionDoc,
                        kind: None,
                        target: Some(slug),
                        session: Some(session),
                        night: Some(date),
                        camera: None,
                        content_hash: None,
                    });
                }
            }
            Ok(())
        })?;
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        out.dedup_by(|a, b| a.rel == b.rel);
        Ok(out)
    }

    /// The SHA-256 cache: relative path → cached hash. Callers must check size and
    /// modification time before trusting an entry.
    pub fn cached_hashes(&self) -> Result<HashMap<String, CachedHash>> {
        self.with_conn(|c| {
            let mut stmt = c.prepare("SELECT path, size, mtime_ns, sha256 FROM file_hash")?;
            let rows = stmt.query_map([], |r| {
                let size: i64 = r.get(1)?;
                Ok((
                    r.get::<_, String>(0)?,
                    CachedHash { size: u64::try_from(size).unwrap_or(0), mtime_ns: r.get(2)?, sha256: r.get(3)? },
                ))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Insert or replace SHA-256 cache entries (relative path → hash), in one transaction.
    pub fn store_hashes(&self, entries: &[(String, CachedHash)]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        self.with_conn_mut(|c| {
            let tx = c.transaction()?;
            {
                let mut stmt = tx.prepare(
                    "INSERT INTO file_hash (path, size, mtime_ns, sha256) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(path) DO UPDATE SET size = excluded.size, mtime_ns = excluded.mtime_ns,
                         sha256 = excluded.sha256",
                )?;
                for (rel, h) in entries {
                    stmt.execute(params![rel, i64::try_from(h.size).unwrap_or(i64::MAX), h.mtime_ns, h.sha256])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// True when the index has a frame with this BLAKE3 content hash (anywhere in the library).
    pub fn has_frame_hash(&self, hash: &str) -> Result<bool> {
        self.with_conn(|c| Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM frame WHERE hash = ?1)", [hash], |r| r.get(0))?))
    }
}
