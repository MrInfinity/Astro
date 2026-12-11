//! Public data types returned by and passed to [`crate::Library`].

use std::path::PathBuf;

use astro_core::{CfaPattern, FrameKind};
use astro_stars::FrameQuality;
use serde::{Deserialize, Serialize};

/// How ingest places files into the library.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportMode {
    /// Copy the file; the original is untouched.
    Copy,
    /// Hard-link the file when source and library share a volume (instant, no extra space),
    /// otherwise copy. The original is untouched; both names refer to the same bytes.
    #[default]
    HardLinkOrCopy,
    /// Move the file into the library (rename, or copy then delete across volumes).
    Move,
}

/// Options for [`crate::Library::ingest`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct IngestOptions {
    /// Target name for light frames; overrides the `OBJECT` header.
    pub target: Option<String>,
    /// Frame kind for every file; overrides headers and folder names.
    pub kind: Option<FrameKind>,
    pub mode: ImportMode,
    /// Run star detection on light frames and store the quality metrics.
    pub analyze: bool,
    /// Observing site name, used in the session folder name.
    pub site: Option<String>,
}

/// Progress of a running ingest, reported after each file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestProgress {
    pub done: usize,
    pub total: usize,
    /// Source path of the file just processed (empty for the initial report).
    pub current: String,
}

/// Outcome of [`crate::Library::ingest`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IngestReport {
    /// Files imported and indexed.
    pub added: usize,
    /// Files whose content hash was already in the library (or repeated in the source).
    pub skipped_duplicates: usize,
    /// `(source path, error message)` of files that could not be imported.
    pub failed: Vec<(String, String)>,
    /// Sessions that received light frames, ascending.
    pub sessions: Vec<i64>,
    /// IDs of the frames added, in source path order.
    pub frames: Vec<i64>,
    /// True when the ingest stopped early because the cancel flag was set. Files finished
    /// before that point are imported and indexed; the rest are untouched.
    pub cancelled: bool,
}

/// Review state of a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameStatus {
    #[default]
    Pending,
    Accepted,
    Rejected,
}

impl FrameStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pending" => Some(Self::Pending),
            "accepted" => Some(Self::Accepted),
            "rejected" => Some(Self::Rejected),
            _ => None,
        }
    }
}

/// Filter for [`crate::Library::frames`]. Every field is optional; `None` matches all.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FrameQuery {
    pub target_id: Option<i64>,
    pub session_id: Option<i64>,
    pub kind: Option<FrameKind>,
    pub status: Option<FrameStatus>,
    /// Camera id (slug, e.g. `nikon-d5600`).
    pub camera: Option<String>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

/// One indexed frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub id: i64,
    /// Session of a light frame; `None` for calibration frames, which live in the shared
    /// per-camera calibration library rather than in a target's session.
    pub session_id: Option<i64>,
    pub target_id: Option<i64>,
    pub kind: FrameKind,
    /// Absolute path of the image file: in the library, or in the archive for an archived frame
    /// whose library copy has been removed (see [`Frame::archived_path`]).
    pub path: PathBuf,
    /// BLAKE3 hash of the file content (hex).
    pub hash: String,
    /// UTC start of exposure (`DATE-OBS`), ISO-8601 without zone.
    pub utc: Option<String>,
    /// Camera clock time (`DATE-LOC`), ISO-8601 without zone.
    pub local: Option<String>,
    /// Observing night (`YYYY-MM-DD`, the date on which the night began).
    pub night: String,
    pub exposure_s: Option<f64>,
    pub iso: Option<u32>,
    pub gain: Option<f64>,
    pub filter: Option<String>,
    pub sensor_temp_c: Option<f64>,
    /// Camera id (slug of the instrument name).
    pub camera: String,
    pub width: u32,
    pub height: u32,
    pub cfa: Option<CfaPattern>,
    pub quality: Option<FrameQuality>,
    pub status: FrameStatus,
    pub reject_reason: Option<String>,
    /// Location of the archived copy when the frame has been archived (see
    /// [`crate::Library::archive_frames`]). [`Frame::path`] then points at the library copy
    /// while it still exists, and at this archive path otherwise, so readers (previews,
    /// stacking) always get a path to the bytes.
    #[serde(default)]
    pub archived_path: Option<PathBuf>,
}

impl Frame {
    /// True when the frame has an archived copy.
    pub fn is_archived(&self) -> bool {
        self.archived_path.is_some()
    }
}

/// One target (object) with totals over its usable (not rejected) light frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub ra_deg: Option<f64>,
    pub dec_deg: Option<f64>,
    pub frame_count: u32,
    pub total_exposure_s: f64,
    /// How many of the `frame_count` frames are archived (their raws live in the archive).
    #[serde(default)]
    pub archived_count: u32,
}

/// One observing session of a target, with totals over its usable (not rejected) lights.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: i64,
    pub target_id: i64,
    /// Night (`YYYY-MM-DD`).
    pub date: String,
    pub site: Option<String>,
    /// Absolute path of the session folder.
    pub path: PathBuf,
    pub light_count: u32,
    pub total_exposure_s: f64,
    /// How many of the `light_count` lights are archived (their raws live in the archive).
    #[serde(default)]
    pub archived_count: u32,
}

/// A master calibration frame to register with [`crate::Library::add_master`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewMaster {
    /// Camera id (slug), as in [`Frame::camera`].
    pub camera: String,
    pub kind: FrameKind,
    pub iso: Option<u32>,
    pub exposure_s: Option<f64>,
    pub temp_c: Option<f64>,
    pub n_frames: u32,
    /// The master file, already written inside the library (normally under
    /// [`crate::Library::master_dir`]).
    pub path: PathBuf,
    pub recipe_hash: Option<String>,
}

/// A registered master calibration frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Master {
    pub id: i64,
    pub camera: String,
    pub kind: FrameKind,
    pub iso: Option<u32>,
    pub exposure_s: Option<f64>,
    pub temp_c: Option<f64>,
    pub n_frames: u32,
    /// Absolute path of the master file.
    pub path: PathBuf,
    pub recipe_hash: Option<String>,
    /// Registration time, RFC 3339 UTC.
    pub created_utc: String,
}

/// A stacked image to register with [`crate::Library::add_stack`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewStack {
    pub target_slug: String,
    /// The stack file, already written inside the library (normally under
    /// [`crate::Library::stack_dir`]).
    pub path: PathBuf,
    pub recipe_hash: Option<String>,
    pub total_exposure_s: f64,
    pub n_frames: u32,
    pub stats_json: serde_json::Value,
}

/// A registered stack.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stack {
    pub id: i64,
    /// Target with `target_slug`, when it exists in the library.
    pub target_id: Option<i64>,
    pub target_slug: String,
    /// Absolute path of the stack file.
    pub path: PathBuf,
    pub recipe_hash: Option<String>,
    pub total_exposure_s: f64,
    pub n_frames: u32,
    pub stats_json: serde_json::Value,
    /// Registration time, RFC 3339 UTC.
    pub created_utc: String,
}
