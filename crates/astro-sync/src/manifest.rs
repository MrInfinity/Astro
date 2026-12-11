//! The sync manifest: what a library has, with content hashes and metadata for filtering.

use std::time::UNIX_EPOCH;

use astro_core::FrameKind;
use astro_library::{CachedHash, FileRole, Library, LibraryFile, slugify};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{Result, SyncError, sha256_file};

/// Schema id of [`Manifest`].
pub const MANIFEST_SCHEMA: &str = "astro-app/sync-manifest@1";

/// The files of a library, as served by `GET /sync/manifest`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// Always [`MANIFEST_SCHEMA`].
    pub schema: String,
    /// Id of the serving library (`library.json`).
    pub library_id: String,
    /// When the manifest was built, RFC 3339 UTC.
    pub generated_utc: String,
    /// Sorted by `path`.
    pub files: Vec<ManifestEntry>,
}

/// One file of a [`Manifest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// Path relative to the library root, `/`-separated.
    pub path: String,
    pub size: u64,
    /// Modification time, nanoseconds since the Unix epoch.
    pub mtime_ns: i64,
    /// Lower-case hex SHA-256 of the content; also the download key (`/sync/files/{sha256}`).
    pub sha256: String,
    pub role: FileRole,
    #[serde(default)]
    pub kind: Option<FrameKind>,
    /// Target slug.
    #[serde(default)]
    pub target: Option<String>,
    /// Session folder (relative path).
    #[serde(default)]
    pub session: Option<String>,
    /// Observing night, `YYYY-MM-DD`.
    #[serde(default)]
    pub night: Option<String>,
    #[serde(default)]
    pub camera: Option<String>,
    /// BLAKE3 content hash of frames, as in the library index (lets a client recognize a frame
    /// it already has under another path).
    #[serde(default)]
    pub content_hash: Option<String>,
}

/// Which files a manifest lists. The default lists everything.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ManifestFilter {
    /// Only files from nights on or after this date (`YYYY-MM-DD`; a longer RFC 3339 value is
    /// cut to its date). Files without a night (masters, stacks) count by their modification
    /// date (UTC). Target documents are always listed.
    pub since: Option<String>,
    /// Only files of this target (name or slug). Calibration frames and masters, which belong
    /// to no target, are then left out unless `calibration` is set.
    pub target: Option<String>,
    /// With `target`: also list calibration frames and masters.
    pub calibration: bool,
}

impl ManifestFilter {
    /// The `since` date, validated.
    fn since_date(&self) -> Result<Option<String>> {
        let Some(s) = self.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) else { return Ok(None) };
        let date = s.get(..10).unwrap_or(s);
        date.parse::<jiff::civil::Date>()
            .map_err(|e| SyncError::Invalid(format!("since {s:?} is not a YYYY-MM-DD date: {e}")))?;
        Ok(Some(date.to_owned()))
    }

    /// Whether `f` passes the target part of the filter.
    fn target_matches(&self, f: &LibraryFile, slug: Option<&str>) -> bool {
        match slug {
            None => true,
            Some(slug) => match &f.target {
                Some(t) => t == slug,
                None => self.calibration,
            },
        }
    }
}

/// UTC date (`YYYY-MM-DD`) of a Unix time in nanoseconds.
fn date_of(mtime_ns: i64) -> String {
    jiff::Timestamp::from_nanosecond(i128::from(mtime_ns))
        .map(|t| t.strftime("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Build the manifest of `lib` restricted by `filter`. Files listed in the index but missing on
/// disk (e.g. archived frames whose archive is offline) are left out. SHA-256 values come from
/// the library's hash cache when size and mtime match; the rest are computed in parallel and
/// cached. Blocking; async callers should use `spawn_blocking`.
pub fn build_manifest(lib: &Library, filter: &ManifestFilter) -> Result<Manifest> {
    let since = filter.since_date()?;
    let slug = filter.target.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(|t| slugify(t, "unknown"));
    let files: Vec<LibraryFile> =
        lib.library_files()?.into_iter().filter(|f| filter.target_matches(f, slug.as_deref())).collect();
    let cache = lib.cached_hashes()?;

    let entries: Vec<Option<(ManifestEntry, bool)>> = files
        .par_iter()
        .map(|f| -> Result<Option<(ManifestEntry, bool)>> {
            let Ok(meta) = std::fs::metadata(&f.path) else { return Ok(None) };
            if !meta.is_file() {
                return Ok(None);
            }
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX));
            if let Some(since) = &since
                && f.role != FileRole::TargetDoc
            {
                let day = f.night.clone().unwrap_or_else(|| date_of(mtime_ns));
                if day.as_str() < since.as_str() {
                    return Ok(None);
                }
            }
            let size = meta.len();
            let (sha256, fresh) = match cache.get(&f.rel) {
                Some(c) if c.size == size && c.mtime_ns == mtime_ns => (c.sha256.clone(), false),
                _ => (sha256_file(&f.path)?, true),
            };
            Ok(Some((
                ManifestEntry {
                    path: f.rel.clone(),
                    size,
                    mtime_ns,
                    sha256,
                    role: f.role,
                    kind: f.kind,
                    target: f.target.clone(),
                    session: f.session.clone(),
                    night: f.night.clone(),
                    camera: f.camera.clone(),
                    content_hash: f.content_hash.clone(),
                },
                fresh,
            )))
        })
        .collect::<Result<_>>()?;

    let mut out = Vec::with_capacity(entries.len());
    let mut new_hashes = Vec::new();
    for (e, fresh) in entries.into_iter().flatten() {
        if fresh {
            new_hashes
                .push((e.path.clone(), CachedHash { size: e.size, mtime_ns: e.mtime_ns, sha256: e.sha256.clone() }));
        }
        out.push(e);
    }
    lib.store_hashes(&new_hashes)?;
    Ok(Manifest {
        schema: MANIFEST_SCHEMA.to_owned(),
        library_id: lib.id().to_owned(),
        generated_utc: jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        files: out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_is_validated_and_cut_to_a_date() {
        let f = |s: &str| ManifestFilter { since: Some(s.into()), ..Default::default() }.since_date();
        assert_eq!(f("2026-12-01").unwrap().as_deref(), Some("2026-12-01"));
        assert_eq!(f("2026-12-01T10:00:00Z").unwrap().as_deref(), Some("2026-12-01"));
        assert!(f("yesterday").is_err());
        assert_eq!(f("  ").unwrap(), None);
    }

    #[test]
    fn mtime_dates_are_utc() {
        assert_eq!(date_of(0), "1970-01-01");
        assert_eq!(date_of(86_400 * 1_000_000_000 + 1), "1970-01-02");
    }
}
