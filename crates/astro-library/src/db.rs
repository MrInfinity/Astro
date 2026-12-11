//! SQLite index: schema, migrations and row mapping.
//!
//! The index holds nothing that is not also on disk (sidecars and folder structure), so a
//! schema change can always be handled by dropping the tables and reindexing. Paths are stored
//! relative to the library root with `/` separators, so a library folder can be moved or copied
//! to another computer.

use std::path::Path;

use astro_core::{CfaPattern, FrameKind};
use astro_stars::FrameQuality;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::error::{LibraryError, Result};
use crate::fsutil::from_rel;
use crate::{Frame, FrameStatus, Master, Session, Stack, Target};

/// Current schema version (`PRAGMA user_version`).
pub const SCHEMA_VERSION: i64 = 2;

const SCHEMA_V1: &str = "
CREATE TABLE target (
    id      INTEGER PRIMARY KEY,
    slug    TEXT NOT NULL UNIQUE,
    name    TEXT NOT NULL,
    ra_deg  REAL,
    dec_deg REAL
);
CREATE TABLE session (
    id        INTEGER PRIMARY KEY,
    target_id INTEGER NOT NULL REFERENCES target(id) ON DELETE CASCADE,
    date      TEXT NOT NULL,
    site      TEXT,
    path      TEXT NOT NULL UNIQUE
);
CREATE INDEX session_target ON session(target_id);
CREATE TABLE frame (
    id            INTEGER PRIMARY KEY,
    session_id    INTEGER REFERENCES session(id) ON DELETE SET NULL,
    target_id     INTEGER REFERENCES target(id) ON DELETE SET NULL,
    kind          TEXT NOT NULL,
    path          TEXT NOT NULL UNIQUE,
    hash          TEXT NOT NULL UNIQUE,
    utc           TEXT,
    local         TEXT,
    night         TEXT NOT NULL,
    exp_s         REAL,
    iso           INTEGER,
    gain          REAL,
    filter        TEXT,
    sensor_temp_c REAL,
    camera        TEXT NOT NULL,
    width         INTEGER NOT NULL,
    height        INTEGER NOT NULL,
    cfa           TEXT,
    stars         INTEGER,
    fwhm          REAL,
    hfr           REAL,
    ecc           REAL,
    bg            REAL,
    noise         REAL,
    snr           REAL,
    score         REAL,
    status        TEXT NOT NULL DEFAULT 'pending',
    reject_reason TEXT
);
CREATE INDEX frame_session ON frame(session_id);
CREATE INDEX frame_target ON frame(target_id);
CREATE INDEX frame_kind_camera ON frame(kind, camera);
CREATE TABLE master (
    id          INTEGER PRIMARY KEY,
    camera      TEXT NOT NULL,
    kind        TEXT NOT NULL,
    iso         INTEGER,
    exp_s       REAL,
    temp_c      REAL,
    n_frames    INTEGER NOT NULL,
    path        TEXT NOT NULL UNIQUE,
    recipe_hash TEXT,
    created_utc TEXT NOT NULL
);
CREATE INDEX master_camera_kind ON master(camera, kind);
CREATE TABLE stack (
    id          INTEGER PRIMARY KEY,
    target_id   INTEGER REFERENCES target(id) ON DELETE SET NULL,
    target_slug TEXT NOT NULL,
    path        TEXT NOT NULL UNIQUE,
    recipe_hash TEXT,
    total_exp_s REAL NOT NULL,
    n_frames    INTEGER NOT NULL,
    stats_json  TEXT NOT NULL,
    created_utc TEXT NOT NULL
);
CREATE INDEX stack_target ON stack(target_id);
";

/// Version 1 → 2: archive location of frames, and the SHA-256 cache used by sync manifests.
/// Applied in place (no reindex needed: both start empty for an existing library).
const MIGRATE_V1_V2: &str = "
ALTER TABLE frame ADD COLUMN archived_path TEXT;
CREATE TABLE file_hash (
    path     TEXT PRIMARY KEY,
    size     INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    sha256   TEXT NOT NULL
);
CREATE INDEX file_hash_sha256 ON file_hash(sha256);
";

const DROP_ALL: &str = "
DROP TABLE IF EXISTS file_hash;
DROP TABLE IF EXISTS stack;
DROP TABLE IF EXISTS master;
DROP TABLE IF EXISTS frame;
DROP TABLE IF EXISTS session;
DROP TABLE IF EXISTS target;
";

/// Open (creating if needed) and configure the index database.
pub fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(LibraryError::Unsupported(format!("{}: cannot enable WAL mode (got {mode})", path.display())));
    }
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")?;
    Ok(conn)
}

/// Bring the schema to [`SCHEMA_VERSION`]. Returns true when the tables were (re)created
/// empty, in which case the caller should reindex from disk.
pub fn migrate(conn: &mut Connection) -> Result<bool> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == SCHEMA_VERSION {
        return Ok(false);
    }
    let tx = conn.transaction()?;
    if version == 1 {
        // Additive change: keep the rows (and their ids) and add the new column and table.
        tx.execute_batch(MIGRATE_V1_V2)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        return Ok(false);
    }
    // The index is derived data: any other version (none yet, or written by a newer build) is
    // rebuilt from the sidecars rather than migrated in place.
    tx.execute_batch(DROP_ALL)?;
    tx.execute_batch(SCHEMA_V1)?;
    tx.execute_batch(MIGRATE_V1_V2)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(true)
}

/// Delete every row (used by reindex inside its transaction). The hash cache is kept: its rows
/// validate themselves by size and modification time.
pub fn clear(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DELETE FROM stack; DELETE FROM master; DELETE FROM frame; DELETE FROM session; DELETE FROM target;",
    )?;
    Ok(())
}

pub fn kind_str(k: FrameKind) -> &'static str {
    match k {
        FrameKind::Light => "light",
        FrameKind::Dark => "dark",
        FrameKind::Flat => "flat",
        FrameKind::Bias => "bias",
        FrameKind::DarkFlat => "darkflat",
    }
}

pub fn parse_kind(s: &str) -> Option<FrameKind> {
    match s {
        "light" => Some(FrameKind::Light),
        "dark" => Some(FrameKind::Dark),
        "flat" => Some(FrameKind::Flat),
        "bias" => Some(FrameKind::Bias),
        "darkflat" => Some(FrameKind::DarkFlat),
        _ => None,
    }
}

fn bad_value(col: usize, what: &str, v: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        col,
        rusqlite::types::Type::Text,
        format!("invalid {what} {v:?} in index").into(),
    )
}

fn kind_col(row: &Row<'_>, col: usize) -> rusqlite::Result<FrameKind> {
    let s: String = row.get(col)?;
    parse_kind(&s).ok_or_else(|| bad_value(col, "frame kind", &s))
}

/// Upsert a target; returns its id. Coordinates already known are kept.
pub fn upsert_target(conn: &Connection, slug: &str, name: &str, ra: Option<f64>, dec: Option<f64>) -> Result<i64> {
    conn.execute(
        "INSERT INTO target (slug, name, ra_deg, dec_deg) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(slug) DO UPDATE SET ra_deg = coalesce(target.ra_deg, excluded.ra_deg),
                                         dec_deg = coalesce(target.dec_deg, excluded.dec_deg)",
        params![slug, name, ra, dec],
    )?;
    Ok(conn.query_row("SELECT id FROM target WHERE slug = ?1", [slug], |r| r.get(0))?)
}

/// Upsert a session by path; returns its id.
pub fn upsert_session(conn: &Connection, target_id: i64, date: &str, site: Option<&str>, rel: &str) -> Result<i64> {
    conn.execute(
        "INSERT INTO session (target_id, date, site, path) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(path) DO NOTHING",
        params![target_id, date, site, rel],
    )?;
    Ok(conn.query_row("SELECT id FROM session WHERE path = ?1", [rel], |r| r.get(0))?)
}

/// A frame row to insert.
pub struct FrameRow<'a> {
    pub session_id: Option<i64>,
    pub target_id: Option<i64>,
    pub rel_path: &'a str,
    pub doc: &'a crate::sidecar::FrameDoc,
}

pub fn insert_frame(conn: &Connection, f: &FrameRow<'_>) -> Result<i64> {
    let d = f.doc;
    let q = d.quality.as_ref();
    conn.prepare_cached(
        "INSERT INTO frame (session_id, target_id, kind, path, hash, utc, local, night, exp_s, iso, gain, filter,
                            sensor_temp_c, camera, width, height, cfa, stars, fwhm, hfr, ecc, bg, noise, snr, score,
                            status, reject_reason, archived_path)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22,
                 ?23, ?24, ?25, ?26, ?27, ?28)",
    )?
    .execute(params![
        f.session_id,
        f.target_id,
        kind_str(d.kind),
        f.rel_path,
        d.hash,
        d.utc,
        d.local,
        d.night,
        d.meta.exposure_s,
        d.meta.iso,
        d.meta.gain,
        d.meta.filter,
        d.meta.sensor_temp_c,
        d.camera,
        d.width,
        d.height,
        d.cfa.map(CfaPattern::as_str),
        q.map(|q| q.stars as i64),
        q.map(|q| q.fwhm),
        q.map(|q| q.hfr),
        q.map(|q| q.eccentricity),
        q.map(|q| q.background),
        q.map(|q| q.noise),
        q.map(|q| q.snr),
        q.map(|q| q.score),
        d.status.as_str(),
        d.reject_reason,
        d.archived_path,
    ])?;
    Ok(conn.last_insert_rowid())
}

pub const FRAME_COLS: &str =
    "f.id, f.session_id, f.target_id, f.kind, f.path, f.hash, f.utc, f.local, f.night, f.exp_s,
    f.iso, f.gain, f.filter, f.sensor_temp_c, f.camera, f.width, f.height, f.cfa, f.stars, f.fwhm, f.hfr, f.ecc, f.bg,
    f.noise, f.snr, f.score, f.status, f.reject_reason, f.archived_path";

/// Where an archived frame's bytes are read from: the library copy when it is still there
/// (archived with [`crate::ArchiveMode::Copy`], or a restore in progress), else the archive.
pub fn data_path(root: &Path, rel: &str, archived: Option<&str>) -> std::path::PathBuf {
    let local = from_rel(root, rel);
    match archived {
        Some(a) if !local.is_file() => std::path::PathBuf::from(a),
        _ => local,
    }
}

pub fn frame_from_row(root: &Path, row: &Row<'_>) -> rusqlite::Result<Frame> {
    let rel: String = row.get(4)?;
    let archived: Option<String> = row.get(28)?;
    let cfa: Option<String> = row.get(17)?;
    let stars: Option<i64> = row.get(18)?;
    let quality = match stars {
        Some(stars) => Some(FrameQuality {
            stars: usize::try_from(stars).unwrap_or(0),
            fwhm: row.get(19)?,
            hfr: row.get(20)?,
            eccentricity: row.get(21)?,
            background: row.get(22)?,
            noise: row.get(23)?,
            snr: row.get(24)?,
            score: row.get(25)?,
        }),
        None => None,
    };
    let status: String = row.get(26)?;
    Ok(Frame {
        id: row.get(0)?,
        session_id: row.get(1)?,
        target_id: row.get(2)?,
        kind: kind_col(row, 3)?,
        path: data_path(root, &rel, archived.as_deref()),
        hash: row.get(5)?,
        utc: row.get(6)?,
        local: row.get(7)?,
        night: row.get(8)?,
        exposure_s: row.get(9)?,
        iso: row.get(10)?,
        gain: row.get(11)?,
        filter: row.get(12)?,
        sensor_temp_c: row.get(13)?,
        camera: row.get(14)?,
        width: row.get(15)?,
        height: row.get(16)?,
        cfa: cfa.as_deref().and_then(CfaPattern::parse),
        quality,
        status: FrameStatus::parse(&status).ok_or_else(|| bad_value(26, "status", &status))?,
        reject_reason: row.get(27)?,
        archived_path: archived.map(std::path::PathBuf::from),
    })
}

/// Usable lights: every light frame that is not rejected.
const USABLE_LIGHT: &str = "f.kind = 'light' AND f.status <> 'rejected'";

pub fn targets(conn: &Connection) -> Result<Vec<Target>> {
    let sql = format!(
        "SELECT t.id, t.slug, t.name, t.ra_deg, t.dec_deg, count(f.id), coalesce(sum(f.exp_s), 0.0),
                count(f.archived_path)
         FROM target t LEFT JOIN frame f ON f.target_id = t.id AND {USABLE_LIGHT}
         GROUP BY t.id ORDER BY t.name COLLATE NOCASE, t.slug"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| {
        Ok(Target {
            id: r.get(0)?,
            slug: r.get(1)?,
            name: r.get(2)?,
            ra_deg: r.get(3)?,
            dec_deg: r.get(4)?,
            frame_count: r.get(5)?,
            total_exposure_s: r.get(6)?,
            archived_count: r.get(7)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn sessions(conn: &Connection, root: &Path, target_id: Option<i64>) -> Result<Vec<Session>> {
    let sql = format!(
        "SELECT s.id, s.target_id, s.date, s.site, s.path, count(f.id), coalesce(sum(f.exp_s), 0.0),
                count(f.archived_path)
         FROM session s LEFT JOIN frame f ON f.session_id = s.id AND {USABLE_LIGHT}
         WHERE ?1 IS NULL OR s.target_id = ?1
         GROUP BY s.id ORDER BY s.date, s.path"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([target_id], |r| {
        let rel: String = r.get(4)?;
        Ok(Session {
            id: r.get(0)?,
            target_id: r.get(1)?,
            date: r.get(2)?,
            site: r.get(3)?,
            path: from_rel(root, &rel),
            light_count: r.get(5)?,
            total_exposure_s: r.get(6)?,
            archived_count: r.get(7)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub const MASTER_COLS: &str = "id, camera, kind, iso, exp_s, temp_c, n_frames, path, recipe_hash, created_utc";

pub fn master_from_row(root: &Path, r: &Row<'_>) -> rusqlite::Result<Master> {
    let rel: String = r.get(7)?;
    Ok(Master {
        id: r.get(0)?,
        camera: r.get(1)?,
        kind: kind_col(r, 2)?,
        iso: r.get(3)?,
        exposure_s: r.get(4)?,
        temp_c: r.get(5)?,
        n_frames: r.get(6)?,
        path: from_rel(root, &rel),
        recipe_hash: r.get(8)?,
        created_utc: r.get(9)?,
    })
}

pub fn insert_master(conn: &Connection, rel: &str, d: &crate::sidecar::MasterDoc) -> Result<i64> {
    conn.execute(
        "INSERT INTO master (camera, kind, iso, exp_s, temp_c, n_frames, path, recipe_hash, created_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(path) DO UPDATE SET camera = excluded.camera, kind = excluded.kind, iso = excluded.iso,
             exp_s = excluded.exp_s, temp_c = excluded.temp_c, n_frames = excluded.n_frames,
             recipe_hash = excluded.recipe_hash, created_utc = excluded.created_utc",
        params![
            d.camera,
            kind_str(d.kind),
            d.iso,
            d.exposure_s,
            d.temp_c,
            d.n_frames,
            rel,
            d.recipe_hash,
            d.created_utc
        ],
    )?;
    Ok(conn.query_row("SELECT id FROM master WHERE path = ?1", [rel], |r| r.get(0))?)
}

pub const STACK_COLS: &str =
    "id, target_id, target_slug, path, recipe_hash, total_exp_s, n_frames, stats_json, created_utc";

pub fn stack_from_row(root: &Path, r: &Row<'_>) -> rusqlite::Result<Stack> {
    let rel: String = r.get(3)?;
    let stats: String = r.get(7)?;
    Ok(Stack {
        id: r.get(0)?,
        target_id: r.get(1)?,
        target_slug: r.get(2)?,
        path: from_rel(root, &rel),
        recipe_hash: r.get(4)?,
        total_exposure_s: r.get(5)?,
        n_frames: r.get(6)?,
        stats_json: serde_json::from_str(&stats)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e)))?,
        created_utc: r.get(8)?,
    })
}

pub fn insert_stack(conn: &Connection, rel: &str, d: &crate::sidecar::StackDoc) -> Result<i64> {
    let target_id: Option<i64> =
        conn.query_row("SELECT id FROM target WHERE slug = ?1", [&d.target_slug], |r| r.get(0)).optional()?;
    let stats = serde_json::to_string(&d.stats).unwrap_or_else(|_| "null".to_owned());
    conn.execute(
        "INSERT INTO stack (target_id, target_slug, path, recipe_hash, total_exp_s, n_frames, stats_json, created_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(path) DO UPDATE SET target_id = excluded.target_id, target_slug = excluded.target_slug,
             recipe_hash = excluded.recipe_hash, total_exp_s = excluded.total_exp_s, n_frames = excluded.n_frames,
             stats_json = excluded.stats_json, created_utc = excluded.created_utc",
        params![target_id, d.target_slug, rel, d.recipe_hash, d.total_exposure_s, d.n_frames, stats, d.created_utc],
    )?;
    Ok(conn.query_row("SELECT id FROM stack WHERE path = ?1", [rel], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_strings_match_serde() {
        for k in [FrameKind::Light, FrameKind::Dark, FrameKind::Flat, FrameKind::Bias, FrameKind::DarkFlat] {
            assert_eq!(serde_json::to_value(k).unwrap(), kind_str(k));
            assert_eq!(parse_kind(kind_str(k)), Some(k));
        }
    }

    #[test]
    fn migrate_creates_schema_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open(&dir.path().join("i.sqlite")).unwrap();
        assert!(migrate(&mut conn).unwrap());
        assert!(!migrate(&mut conn).unwrap());
        conn.pragma_update(None, "user_version", 99).unwrap();
        assert!(migrate(&mut conn).unwrap());
        let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
    }
}
