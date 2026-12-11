//! Rebuild the index from the folder library.
//!
//! Frames, masters and stacks are found by their sidecars (`<file>.json` with a known
//! `schema`) anywhere under the library root except `cache/`. A frame's target and session
//! come from where it lies (`targets/<slug>/sessions/<folder>/...`), with names and dates from
//! `target.json` / `session.json` when present, so moving a session folder between targets is
//! enough to reassign it. Sidecars whose data file is missing (unless the frame is archived),
//! or that cannot be parsed, are skipped.
//!
//! [`refresh`] is the non-destructive variant: it adds what the index does not know yet and
//! keeps existing rows (and their ids).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::db;
use crate::error::Result;
use crate::fsutil::{to_rel, walk_files};
use crate::sidecar::{
    FRAME_SCHEMA, FrameDoc, MASTER_SCHEMA, MasterDoc, SESSION_SCHEMA, STACK_SCHEMA, SessionDoc, StackDoc,
    TARGET_SCHEMA, TargetDoc, read_json, schema_of,
};

/// Documents found on disk.
#[derive(Default)]
struct Found {
    targets: BTreeMap<String, TargetDoc>,
    /// Session rel path → (target slug, doc).
    sessions: BTreeMap<String, (String, Option<SessionDoc>)>,
    /// (image rel path, doc, session rel path, target slug).
    frames: Vec<(String, FrameDoc, Option<String>, Option<String>)>,
    masters: Vec<(String, MasterDoc)>,
    stacks: Vec<(String, StackDoc)>,
}

/// `(target slug, session rel)` of a file at `rel`, from the folder structure.
fn place_of(rel: &str) -> (Option<String>, Option<String>) {
    let parts: Vec<&str> = rel.split('/').collect();
    match parts.as_slice() {
        ["targets", slug, "sessions", session, _, ..] => {
            (Some((*slug).to_owned()), Some(format!("targets/{slug}/sessions/{session}")))
        }
        ["targets", slug, ..] => (Some((*slug).to_owned()), None),
        _ => (None, None),
    }
}

fn from_value<T: serde::de::DeserializeOwned>(v: Value) -> Option<T> {
    serde_json::from_value(v).ok()
}

fn scan(root: &Path) -> Result<Found> {
    let cache = root.join("cache");
    let files = walk_files(root, &|d: &Path| d == cache)?;
    let mut found = Found::default();
    for path in files {
        let Some(rel) = to_rel(root, &path) else { continue };
        let Some(data_rel) = rel.strip_suffix(".json") else { continue };
        let Ok(value) = read_json::<Value>(&path) else { continue };
        let Some(schema) = schema_of(&value).map(str::to_owned) else { continue };
        let data_exists = || root.join(data_rel).is_file();
        match schema.as_str() {
            TARGET_SCHEMA => {
                if let (["targets", slug, "target.json"], Some(doc)) =
                    (rel.split('/').collect::<Vec<_>>().as_slice(), from_value::<TargetDoc>(value))
                {
                    found.targets.insert((*slug).to_owned(), doc);
                }
            }
            SESSION_SCHEMA => {
                if let (Some(dir), Some(doc)) = (rel.strip_suffix("/session.json"), from_value::<SessionDoc>(value))
                    && let ["targets", slug, "sessions", _] = dir.split('/').collect::<Vec<_>>().as_slice()
                {
                    found.sessions.insert(dir.to_owned(), ((*slug).to_owned(), Some(doc)));
                }
            }
            FRAME_SCHEMA => {
                if let Some(doc) = from_value::<FrameDoc>(value)
                    && (doc.archived_path.is_some() || data_exists())
                {
                    let (target, session) = place_of(data_rel);
                    found.frames.push((data_rel.to_owned(), doc, session, target));
                }
            }
            MASTER_SCHEMA if data_exists() => {
                if let Some(doc) = from_value::<MasterDoc>(value) {
                    found.masters.push((data_rel.to_owned(), doc));
                }
            }
            STACK_SCHEMA if data_exists() => {
                if let Some(doc) = from_value::<StackDoc>(value) {
                    found.stacks.push((data_rel.to_owned(), doc));
                }
            }
            _ => {}
        }
    }
    Ok(found)
}

/// Replace the index content with what is on disk. Returns the number of frames indexed.
pub fn reindex(root: &Path, conn: &mut Connection) -> Result<usize> {
    apply(root, conn, true)
}

/// Add files described by sidecars on disk that the index does not know yet (e.g. after a sync
/// or a manual copy into the library). Existing frames keep their ids; their review status and
/// archive location are refreshed from the sidecars. Returns the number of frames added.
pub fn refresh(root: &Path, conn: &mut Connection) -> Result<usize> {
    apply(root, conn, false)
}

fn apply(root: &Path, conn: &mut Connection, clear: bool) -> Result<usize> {
    let mut found = scan(root)?;

    // Folders without their documents still count: targets/sessions are implied by frames.
    for (_, doc, session, target) in &found.frames {
        if let Some(slug) = target {
            found.targets.entry(slug.clone()).or_insert_with(|| TargetDoc {
                schema: TARGET_SCHEMA.to_owned(),
                name: slug.clone(),
                ra_deg: doc.meta.ra_deg,
                dec_deg: doc.meta.dec_deg,
                extra: Default::default(),
            });
            if let Some(s) = session {
                found.sessions.entry(s.clone()).or_insert_with(|| (slug.clone(), None));
            }
        }
    }

    let tx = conn.transaction()?;
    if clear {
        db::clear(&tx)?;
    }
    let mut target_ids = BTreeMap::new();
    for (slug, doc) in &found.targets {
        target_ids.insert(slug.clone(), db::upsert_target(&tx, slug, &doc.name, doc.ra_deg, doc.dec_deg)?);
    }
    // Night of a session without session.json: the folder's date prefix, else its first frame's.
    let first_night: BTreeMap<&str, &str> =
        found.frames.iter().rev().filter_map(|(_, doc, s, _)| s.as_deref().map(|s| (s, doc.night.as_str()))).collect();
    let mut session_ids = BTreeMap::new();
    for (rel, (slug, doc)) in &found.sessions {
        let folder = rel.rsplit('/').next().unwrap_or_default();
        let (date, site) = match doc {
            Some(d) => (d.date.clone(), d.site.clone()),
            None => {
                let prefix = folder.get(..10).filter(|p| p.parse::<jiff::civil::Date>().is_ok());
                let date = prefix.or_else(|| first_night.get(rel.as_str()).copied()).unwrap_or("undated");
                (date.to_owned(), None)
            }
        };
        let Some(&target_id) = target_ids.get(slug) else { continue };
        session_ids.insert(rel.clone(), db::upsert_session(&tx, target_id, &date, site.as_deref(), rel)?);
    }
    let mut hashes = HashSet::new();
    let mut count = 0;
    for (rel, doc, session, target) in &found.frames {
        // The same content stored twice (e.g. a manual copy): index the first path only.
        if !hashes.insert(doc.hash.clone()) {
            continue;
        }
        if !clear {
            let existing: Option<String> = tx
                .query_row("SELECT path FROM frame WHERE path = ?1 OR hash = ?2", params![rel, doc.hash], |r| r.get(0))
                .optional()?;
            if let Some(path) = existing {
                if &path == rel {
                    tx.execute(
                        "UPDATE frame SET status = ?1, reject_reason = ?2, archived_path = ?3 WHERE path = ?4",
                        params![doc.status.as_str(), doc.reject_reason, doc.archived_path, rel],
                    )?;
                }
                continue;
            }
        }
        let row = db::FrameRow {
            session_id: session.as_ref().and_then(|s| session_ids.get(s).copied()),
            target_id: target.as_ref().and_then(|t| target_ids.get(t).copied()),
            rel_path: rel,
            doc,
        };
        db::insert_frame(&tx, &row)?;
        count += 1;
    }
    for (rel, doc) in &found.masters {
        db::insert_master(&tx, rel, doc)?;
    }
    for (rel, doc) in &found.stacks {
        db::insert_stack(&tx, rel, doc)?;
    }
    tx.commit()?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_from_paths() {
        assert_eq!(
            place_of("targets/m42/sessions/2026-12-08_site/lights/nofilter/a.fits"),
            (Some("m42".to_owned()), Some("targets/m42/sessions/2026-12-08_site".to_owned())),
        );
        assert_eq!(place_of("targets/m42/misc/a.fits"), (Some("m42".to_owned()), None));
        assert_eq!(place_of("calibration/cam/darks/2026-12-08/a.fits"), (None, None));
    }
}
