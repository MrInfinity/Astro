//! JSON documents stored next to library files. They are the source of truth: the SQLite
//! index is rebuilt from them by [`crate::Library::reindex`].
//!
//! Every document has a `schema` field (`astro-app/<kind>@<major>`). Unknown fields are kept
//! (`extra`) so that newer writers' data survives a status update by this version.

use std::path::Path;

use astro_core::{CfaPattern, FrameKind, FrameMeta};
use astro_stars::FrameQuality;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::FrameStatus;
use crate::error::{LibraryError, Result, io_err, json_err};
use crate::fsutil::write_atomic;

pub const LIBRARY_SCHEMA: &str = "astro-app/library@1";
pub const TARGET_SCHEMA: &str = "astro-app/target@1";
pub const SESSION_SCHEMA: &str = "astro-app/session@1";
pub const FRAME_SCHEMA: &str = "astro-app/frame@1";
pub const MASTER_SCHEMA: &str = "astro-app/master@1";
pub const STACK_SCHEMA: &str = "astro-app/stack@1";

/// `library.json` at the library root.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LibraryManifest {
    pub schema: String,
    pub id: String,
    pub created_utc: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `targets/<slug>/target.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TargetDoc {
    pub schema: String,
    pub name: String,
    #[serde(default)]
    pub ra_deg: Option<f64>,
    #[serde(default)]
    pub dec_deg: Option<f64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `targets/<slug>/sessions/<night>_<site>/session.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionDoc {
    pub schema: String,
    /// Night, `YYYY-MM-DD`.
    pub date: String,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `<frame file>.json`, next to every imported frame.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrameDoc {
    pub schema: String,
    pub hash: String,
    pub kind: FrameKind,
    pub camera: String,
    pub night: String,
    #[serde(default)]
    pub utc: Option<String>,
    #[serde(default)]
    pub local: Option<String>,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub cfa: Option<CfaPattern>,
    /// All acquisition metadata read from the file header.
    #[serde(default)]
    pub meta: FrameMeta,
    #[serde(default)]
    pub quality: Option<FrameQuality>,
    #[serde(default)]
    pub status: FrameStatus,
    #[serde(default)]
    pub reject_reason: Option<String>,
    #[serde(default)]
    pub original_path: Option<String>,
    #[serde(default)]
    pub imported_utc: Option<String>,
    /// Absolute path of the archived copy (see [`crate::Library::archive_frames`]); the
    /// library copy may be gone. Absent for frames that were never archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_path: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `<master file>.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MasterDoc {
    pub schema: String,
    pub camera: String,
    pub kind: FrameKind,
    #[serde(default)]
    pub iso: Option<u32>,
    #[serde(default)]
    pub exposure_s: Option<f64>,
    #[serde(default)]
    pub temp_c: Option<f64>,
    pub n_frames: u32,
    #[serde(default)]
    pub recipe_hash: Option<String>,
    pub created_utc: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `<stack file>.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StackDoc {
    pub schema: String,
    pub target_slug: String,
    #[serde(default)]
    pub recipe_hash: Option<String>,
    pub total_exposure_s: f64,
    pub n_frames: u32,
    #[serde(default)]
    pub stats: Value,
    pub created_utc: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Path of the sidecar of `file` (`<file>.json`).
pub fn sidecar_path(file: &Path) -> std::path::PathBuf {
    let mut s = file.as_os_str().to_owned();
    s.push(".json");
    s.into()
}

/// Read and parse a JSON document.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = std::fs::read(path).map_err(io_err(path))?;
    serde_json::from_slice(&bytes).map_err(json_err(path))
}

/// Serialize `doc` (pretty) and write it atomically.
pub fn write_json<T: Serialize>(path: &Path, doc: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(doc).map_err(json_err(path))?;
    bytes.push(b'\n');
    write_atomic(path, &bytes)
}

/// The `schema` of a JSON document, without parsing the rest into a type.
pub fn schema_of(v: &Value) -> Option<&str> {
    v.get("schema").and_then(Value::as_str)
}

/// Check that `schema` has the expected family and a major version we understand.
pub fn check_schema(path: &Path, schema: &str, expected: &str) -> Result<()> {
    if schema == expected {
        return Ok(());
    }
    let family = |s: &str| s.split('@').next().unwrap_or_default().to_owned();
    if family(schema) == family(expected) {
        Err(LibraryError::Unsupported(format!(
            "{}: schema {schema} is newer than this version understands ({expected})",
            path.display()
        )))
    } else {
        Err(LibraryError::Invalid(format!("{}: expected schema {expected}, found {schema}", path.display())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_appends_json() {
        assert_eq!(sidecar_path(Path::new("a/b/DSC_1.NEF")), Path::new("a/b/DSC_1.NEF.json"));
    }

    #[test]
    fn unknown_fields_survive_round_trip() {
        let text = r#"{"schema":"astro-app/session@1","date":"2026-12-08","site":null,"weather":{"seeing":2.1}}"#;
        let doc: SessionDoc = serde_json::from_str(text).unwrap();
        let back = serde_json::to_value(&doc).unwrap();
        assert_eq!(back["weather"]["seeing"], 2.1);
    }

    #[test]
    fn schema_versions() {
        let p = Path::new("x.json");
        assert!(check_schema(p, FRAME_SCHEMA, FRAME_SCHEMA).is_ok());
        assert!(matches!(check_schema(p, "astro-app/frame@2", FRAME_SCHEMA), Err(LibraryError::Unsupported(_))));
        assert!(matches!(check_schema(p, MASTER_SCHEMA, FRAME_SCHEMA), Err(LibraryError::Invalid(_))));
    }
}
